//! NZXT Kraken (Z / 2024 family): status and LCD.
//!
//! The LCD protocol is ported from liquidctl's `kraken3` driver
//! (GPL-3.0-or-later, © liquidctl contributors). Differences from liquidctl:
//! - replies are matched on their prefix (command + 1) instead of taking the
//!   next report, because the kernel driver keeps status reports streaming;
//! - rotation is done here in software, in any angle (the Elite V2 ignores
//!   liquidctl's 90° orientation command).

use anyhow::{Context, Result, bail, ensure};
use hidapi::{HidApi, HidDevice};
use image::{DynamicImage, RgbaImage, imageops::FilterType};
use nusb::MaybeFuture;
use nusb::transfer::{Bulk, Out};
use std::ffi::{CStr, CString};
use std::path::Path;
use std::time::Duration;

const VID: u16 = 0x1E71;
const REPORT: usize = 64;
const LCD_TOTAL_MEMORY: usize = 24320; // in 1 KiB pages
const MAX_READ_ATTEMPTS: usize = 12;

/// GIF logical-screen side we accept decoding. The LCDs are at most 640 px, so 4096 is
/// generous for any real source image; bigger is only ever a crafted or corrupt header.
const MAX_GIF_SIDE: u32 = 4096;

/// GIF frames we re-encode for the LCD. Each frame is resized, rotated and quantized, so a
/// long screen-recording GIF would keep the cooler worker busy for minutes with no way to
/// cancel; past this many frames the upload fails up front instead.
const MAX_GIF_FRAMES: usize = 600;

/// (product id, name, lcd side in px, bulk chunk size). The 2023 models are driven by the
/// same protocol as the 2024 ones (liquidctl's KrakenZ3 match table lists them in the same
/// class, 2 MiB bulk chunks); liquidctl marks the 2023 Elite "(broken)" in its description,
/// so treat its LCD as untested on real hardware.
const MODELS: &[(u16, &str, u32, usize)] = &[
    (0x3008, "NZXT Kraken Z", 320, 512),
    (0x300C, "NZXT Kraken 2023 Elite", 640, 2 * 1024 * 1024),
    (0x300E, "NZXT Kraken 2023", 240, 2 * 1024 * 1024),
    (0x3012, "NZXT Kraken Elite (2024)", 640, 2 * 1024 * 1024),
    (0x3014, "NZXT Kraken Plus (2024)", 240, 2 * 1024 * 1024),
];

#[derive(Clone, Debug, Default)]
pub struct Status {
    /// None = the hwmon file was unreadable or held a non-finite value: unknown, not a
    /// fake 0.0 °C / 0 rpm reading
    pub liquid_c: Option<f32>,
    pub pump_rpm: Option<u32>,
    pub pump_pct: Option<f32>,
    pub fan_rpm: Option<u32>,
    pub fan_pct: Option<f32>,
}

/// An LCD upload outcome. `wiped` is set as soon as the LCD was switched to the liquid
/// screen (the display no longer shows the old image — even if a later bucket deletion
/// failed and the wipe is incomplete) and the upload then failed: the UI must forget the
/// old image either way.
pub struct Upload {
    pub r: Result<()>,
    pub wiped: bool,
}

pub struct Kraken {
    pub name: &'static str,
    side: u32,
    chunk: usize,
    hid: HidDevice,
    pid: u16,
    /// the device node we opened, see `present_in`
    path: CString,
    /// firmware major, read at open for the one model that needs it (0x300E);
    /// None = unknown (read failed or truncated reply) — refused by upload_gate there
    fw_major: Option<u8>,
}

/// Firmware major from a firmware-info reply — None when the reply is too short to hold
/// the version bytes or has the wrong prefix: a truncated reply must not read as version 0.
/// Request [0x10, 0x01] is answered by [0x11, 0x01] with the version at 0x11..0x14
/// (liquidctl `parse_firm_info`).
fn fw_major_from_reply(buf: &[u8; REPORT], n: usize) -> Option<u8> {
    (n >= 0x14 && buf[..2] == [0x11, 0x01]).then_some(buf[0x11])
}

/// Why an LCD upload must refuse before sending anything, if so. liquidctl gates only the
/// Kraken 2023 (0x300E) running firmware 2.x away from the legacy bucket transfer: there it
/// fails with `missing messages (attempts=12, missing=1)` (after possibly wiping the LCD),
/// and GIF uploads are unsupported outright (liquidctl issue #631). The 2023 Elite (0x300C)
/// and the 2024 models are not affected. On the 0x300E an UNKNOWN firmware is refused too:
/// fw 2.x is only detectable by that read, and a failed/truncated read must not silently
/// allow the broken legacy path.
fn upload_gate(pid: u16, fw_major: Option<u8>, gif: bool) -> Option<anyhow::Error> {
    if pid == 0x300E && !matches!(fw_major, Some(fw) if fw != 2) {
        let why = match fw_major {
            Some(2) if gif => "Kraken 2023 firmware 2.x does not support GIF uploads (liquidctl issue #631)",
            Some(2) => "Kraken 2023 firmware 2.x needs a different LCD image transfer path (liquidctl issue #631)",
            _ => "Kraken 2023 firmware version unknown (read failed or truncated); refusing rather than risking the legacy path that fails on firmware 2.x",
        };
        return Some(anyhow::Error::msg(format!("{why}; refusing before sending anything")));
    }
    None
}

impl Kraken {
    /// Ok(None): no supported Kraken plugged in. Err: one is there but can't be opened
    /// (on Linux usually no permission: hidraw is root-only without a udev rule).
    pub fn open(api: &HidApi) -> Result<Option<Self>> {
        for info in api.device_list() {
            if info.vendor_id() != VID {
                continue;
            }
            if let Some(&(pid, name, side, chunk)) =
                MODELS.iter().find(|m| m.0 == info.product_id())
            {
                let hid = info.open_device(api).with_context(|| format!("found {name} but can't open it"))?;
                let mut k = Self { name, side, chunk, hid, pid, path: info.path().to_owned(), fw_major: None };
                if pid == 0x300E {
                    // detect firmware 2.x, which liquidctl keeps off the legacy LCD path
                    k.fw_major = k.read_fw_major();
                }
                return Ok(Some(k));
            }
        }
        Ok(None)
    }

    fn write(&self, data: &[u8]) -> Result<()> {
        let mut buf = [0u8; REPORT];
        buf[..data.len()].copy_from_slice(data);
        self.hid.write(&buf)?;
        Ok(())
    }

    fn clear(&self) {
        let mut buf = [0u8; REPORT];
        while matches!(self.hid.read_timeout(&mut buf, 0), Ok(n) if n > 0) {}
    }

    fn read_until(&self, prefix: [u8; 2]) -> Result<[u8; REPORT]> {
        for _ in 0..MAX_READ_ATTEMPTS {
            // zero each attempt: a short read must not keep leftover bytes from the last reply
            let mut buf = [0u8; REPORT];
            let n = self.hid.read_timeout(&mut buf, 1000)?;
            // a truncated report is not an answer: brightness 0 / empty slots would look real
            if n == REPORT && buf[..2] == prefix {
                return Ok(buf);
            }
        }
        bail!("Kraken didn't answer {:02x} {:02x}", prefix[0], prefix[1])
    }

    /// Send a command and wait for its reply (reply prefix = command + 1).
    fn transact(&self, data: &[u8]) -> Result<[u8; REPORT]> {
        self.clear();
        self.write(data)?;
        self.read_until([data[0] + 1, data[1]])
    }

    /// Firmware major (request [0x10, 0x01] → reply [0x11, 0x01], version at 0x11..0x14).
    /// None = the read failed or the reply was truncated — never a fake version 0.
    fn read_fw_major(&self) -> Option<u8> {
        self.clear();
        self.write(&[0x10, 0x01]).ok()?;
        let mut buf = [0u8; REPORT];
        for _ in 0..MAX_READ_ATTEMPTS {
            let n = self.hid.read_timeout(&mut buf, 1000).ok()?;
            if n >= 2 && buf[..2] == [0x11, 0x01] {
                return fw_major_from_reply(&buf, n);
            }
        }
        None
    }

    /// (brightness %, orientation 0..3)
    pub fn lcd_info(&self) -> Result<(u8, u8)> {
        let msg = self.transact(&[0x30, 0x01])?;
        Ok((msg[0x18], msg[0x1A]))
    }

    pub fn set_brightness(&self, pct: u8) -> Result<()> {
        let (_, orientation) = self.lcd_info()?;
        self.write(&[0x30, 0x02, 0x01, pct.min(100), 0, 0, 0x01, orientation])
    }

    /// Show the cooler's built-in liquid temperature screen.
    pub fn show_liquid(&self) -> Result<()> {
        ensure_taken(self.switch_bucket(0, 0x02), "switch to liquid mode")
    }

    /// Show a still image, rotated clockwise by `angle` degrees.
    pub fn show_image(&self, path: &Path, angle: f32) -> Upload {
        // refuse before any device I/O when this firmware can't take the legacy path
        if let Some(e) = upload_gate(self.pid, self.fw_major, false) {
            return Upload { r: Err(e), wiped: false };
        }
        match open_image(path).with_context(|| format!("open {}", path.display())) {
            Ok(img) => {
                let frame = self.prepare(img.to_rgba8(), angle);
                // liquidctl's static format: R, G, B, 0 per pixel
                let data: Vec<u8> = frame.pixels().flat_map(|p| [p[0], p[1], p[2], 0]).collect();
                self.send(&data, 0x02)
            }
            Err(e) => Upload { r: Err(e), wiped: false },
        }
    }

    /// Show an animated GIF, every frame rotated clockwise by `angle` degrees.
    pub fn show_gif(&self, path: &Path, angle: f32) -> Upload {
        // GIFs must never run over the legacy path on firmware 2.x: refuse up front
        if let Some(e) = upload_gate(self.pid, self.fw_major, true) {
            return Upload { r: Err(e), wiped: false };
        }
        match gif_for_lcd(path, self.side, angle) {
            Ok(out) => self.send(&out, 0x01),
            Err(e) => Upload { r: Err(e), wiped: false },
        }
    }

    /// Is the device still on the USB bus? Cheap enough for the worker's idle loop; an
    /// unplugged cooler must not stay "connected" until a command happens to fail.
    pub fn present(&self, api: &mut HidApi) -> bool {
        let _ = api.refresh_devices();
        present_in(api.device_list().map(|d| (d.vendor_id(), d.product_id(), d.path())), self.pid, &self.path)
    }

    fn prepare(&self, img: RgbaImage, angle: f32) -> RgbaImage {
        prepared(img, self.side, angle)
    }

    // ---- bucket memory management (liquidctl `_send_data` and friends) ----

    fn send(&self, data: &[u8], kind: u8) -> Upload {
        let mut wiped = false;
        let r = (|| {
            let mut bulk = self.open_bulk()?;
            self.transact(&[0x36, 0x03])?; // unknown, liquidctl sends it first

            let buckets: Vec<[u8; REPORT]> = (0..16u8)
                .map(|i| self.transact(&[0x30, 0x04, i]))
                .collect::<Result<_>>()?;
            let mut index = prepare_bucket(&buckets, &mut wiped, |i| self.delete_bucket(i))?;

            let mut header = vec![0x12, 0xFA, 0x01, 0xE8, 0xAB, 0xCD, 0xEF, 0x98, 0x76, 0x54, 0x32, 0x10];
            header.extend([kind, 0, 0, 0]);
            header.extend((data.len() as u32).to_le_bytes());

            let pages = (header.len() + data.len()).div_ceil(1024);
            let start = match memory_offset(&buckets, index as usize, pages) {
                Some(start) => start,
                None => {
                    // The liquid-mode switch invalidates the display immediately: the old
                    // image is gone from the LCD even if a later bucket deletion fails, so
                    // report the invalidation now and keep it through the error. (Device
                    // command order unchanged: switch to liquid first, then the deletions.)
                    ensure_taken(self.switch_bucket(0, 0x02), "switch to liquid mode")?;
                    wiped = true;
                    self.delete_all_buckets().map_err(|e| {
                        e.context("the LCD was switched to the liquid screen, but not every stored image could be deleted")
                    })?;
                    index = 0;
                    [0, 0]
                }
            };
            let size = (pages as u16).to_le_bytes();
            let ok = self.transact(&[0x32, 0x01, index, index + 1, start[0], start[1], size[0], size[1], 0x01])?;
            ensure!(ok[14] == 1, "Kraken refused the LCD memory setup");

            self.transact(&[0x36, 0x01, index])?; // start transfer
            bulk_write(&mut bulk, header)?;
            for chunk in data.chunks(self.chunk) {
                bulk_write(&mut bulk, chunk.to_vec())?;
            }
            self.write(&[0x36, 0x02])?; // end transfer
            ensure_taken(self.switch_bucket(index, 0x04), "switch to the new image")?;
            Ok(())
        })();
        let r = r.map_err(|e| if wiped { e.context("no usable free LCD space was available") } else { e });
        Upload { r, wiped }
    }

    fn open_bulk(&self) -> Result<nusb::Endpoint<Bulk, Out>> {
        let info = nusb::list_devices()
            .wait()?
            .find(|d| d.vendor_id() == VID && d.product_id() == self.pid)
            .context("Kraken USB device not found")?;
        let iface = info.open().wait()?.claim_interface(0).wait()?;
        Ok(iface.endpoint::<Bulk, Out>(0x02)?)
    }

    fn delete_bucket(&self, index: u8) -> Result<bool> {
        Ok(self.transact(&[0x32, 0x02, index])?[14] == 1)
    }

    /// Delete every stored image. The caller switches to liquid mode first (that switch
    /// is what invalidates the display); this only removes the buckets.
    fn delete_all_buckets(&self) -> Result<()> {
        for i in 0..16 {
            // a slot that refuses to delete keeps its old offset/size; the wipe must fail
            // instead of letting the next upload be written over it
            ensure_taken(self.delete_bucket(i), &format!("free LCD memory slot {i}"))?;
        }
        Ok(())
    }

    fn switch_bucket(&self, index: u8, mode: u8) -> Result<bool> {
        Ok(self.transact(&[0x38, 0x01, mode, index])?[14] == 1)
    }
}

fn prepare_bucket(buckets: &[[u8; REPORT]], wiped: &mut bool, mut delete: impl FnMut(u8) -> Result<bool>) -> Result<u8> {
    // Only a definite refusal permits another attempt. Exhaust empty
    // slots before sacrificing a stored image, even if they are not adjacent.
    for filled in [false, true] {
        for (index, bucket) in buckets.iter().take(16).enumerate() {
            if bucket[15..].iter().any(|&x| x != 0) != filled {
                continue;
            }
            let index = index as u8;
            let result = delete(index);
            if matches!(result, Ok(false)) {
                continue;
            }
            // A lost reply may mean the deletion already happened.
            *wiped = filled;
            result?;
            if filled {
                ensure_taken(delete(index), "prepare the selected LCD memory slot")?;
            }
            return Ok(index);
        }
    }
    bail!("Kraken refused every LCD memory slot")
}

/// The device answers a command with byte 14 == 1 when it took it (busy/older firmware answer
/// something else). A refusal must surface as an error, never as a silent success: the UI
/// would report "done" while the LCD still shows the old screen and settings forget the image.
fn ensure_taken(r: Result<bool>, what: &str) -> Result<()> {
    let taken = r?;
    ensure!(taken, "Kraken didn't {what}");
    Ok(())
}

/// The centered square of an image: the LCD's aspect ratio. Crop BEFORE resizing:
/// resize_to_fill scales first and crops after, so a very wide/short frame makes a huge
/// intermediate — a 4096×1 frame becomes 2,621,440×640 ≈ 6.7 GB RGBA and aborts the process
/// before any size check can run. Cropping first keeps the largest intermediate at min(w, h)²
/// and the following uniform resize is the same scale resize_to_fill would have used.
pub fn center_square(img: &RgbaImage) -> RgbaImage {
    let (w, h) = (img.width(), img.height());
    let m = w.min(h);
    image::imageops::crop_imm(img, (w - m) / 2, (h - m) / 2, m, m).to_image()
}

/// Resize to the LCD and rotate clockwise by `angle` degrees. A non-finite angle (a corrupt
/// settings.json can hold one: JSON has no NaN, but an overflow like 1e999 parses to
/// infinity) counts as no rotation — `rem_euclid` would turn it into NaN and the upload
/// into a black screen. `prepared` instead of the `prepare` method so tests can run it
/// without hardware.
fn prepared(img: RgbaImage, side: u32, angle: f32) -> RgbaImage {
    let mut img = center_square(&img);
    // The LCD ignores alpha and would show the color hidden under transparent pixels (often
    // white). Put the image on black, like the preview does.
    for p in img.pixels_mut() {
        let a = u16::from(p[3]);
        for c in &mut p.0[..3] {
            *c = (u16::from(*c) * a / 255) as u8;
        }
        p[3] = 255;
    }
    let img = DynamicImage::ImageRgba8(img)
        .resize_exact(side, side, FilterType::CatmullRom)
        .to_rgba8();
    let angle = if angle.is_finite() { angle.rem_euclid(360.0) } else { 0.0 };
    if angle == 0.0 {
        return img;
    }
    imageproc::geometric_transformations::rotate_about_center(
        &img,
        angle.to_radians(),
        imageproc::geometric_transformations::Interpolation::Bilinear,
        imageproc::geometric_transformations::Border::Constant(image::Rgba([0, 0, 0, 255])),
    )
}

/// Decode `path` frame by frame and re-encode it for the LCD (`side` px, rotated clockwise
/// by `angle`), failing as soon as the encoded size passes the LCD limit. Free function
/// (not a method) so tests can run it without hardware.
///
/// `GifDecoder::new` alone sets `Limits::no_limits()`, and the frame iterator then
/// allocates a full canvas of the GIF's logical screen size — a header claiming
/// 65535×65535 in a few dozen bytes would allocate ~17 GB and abort the process (a failed
/// allocation calls `handle_alloc_error`, which `catch_unwind` can't catch). The limits
/// below make that a clean error: the 512 MiB `max_alloc` caps every buffer, and the
/// per-side cap rejects the crafted header in `set_limits` before any frame is decoded.
fn gif_for_lcd(path: &Path, side: u32, angle: f32) -> Result<Vec<u8>> {
    use image::AnimationDecoder;
    use image::ImageDecoder;
    use image::codecs::gif::{GifDecoder, GifEncoder, Repeat};
    let file = std::io::BufReader::new(std::fs::File::open(path)?);
    let mut dec = GifDecoder::new(file)?;
    let mut limits = image::Limits::default(); // max_alloc: 512 MiB
    limits.max_image_width = Some(MAX_GIF_SIDE);
    limits.max_image_height = Some(MAX_GIF_SIDE);
    dec.set_limits(limits)?;
    // Decode one frame at a time so a huge GIF can't be pulled into RAM whole.
    let frames = dec.into_frames();
    // Encode into a sink that fails as soon as the size passes the LCD limit, so a
    // GIF with thousands of frames aborts mid-encode instead of growing without bound.
    let mut out = LimitedWriter::default();
    {
        let mut enc = GifEncoder::new_with_speed(&mut out, 10);
        enc.set_repeat(Repeat::Infinite)?;
        let mut n = 0usize;
        for (i, f) in frames.enumerate() {
            ensure!(
                i < MAX_GIF_FRAMES,
                "GIF has more than {MAX_GIF_FRAMES} frames; the LCD upload would take too long"
            );
            let f = f?;
            let delay = f.delay();
            let img = prepared(f.into_buffer(), side, angle);
            enc.encode_frame(image::Frame::from_parts(img, 0, 0, delay))?;
            n += 1;
        }
        ensure!(n > 0, "GIF has no frames");
    }
    let out = out.buf;
    ensure!(
        out.len() / 1000 < LCD_TOTAL_MEMORY,
        "GIF is {} MB after resizing; the LCD holds 24 MB",
        out.len() / 1_000_000
    );
    Ok(out)
}

/// `Write` sink for the re-encoded GIF: keeps the bytes and fails once the encoded size
/// passes the LCD limit (same math as the final check in `gif_for_lcd`), so a huge GIF
/// aborts mid-encode instead of growing the buffer without bound.
#[derive(Default)]
struct LimitedWriter {
    buf: Vec<u8>,
}

impl std::io::Write for LimitedWriter {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(data);
        if self.buf.len() / 1000 >= LCD_TOTAL_MEMORY {
            return Err(std::io::Error::other(format!(
                "GIF is {} MB after resizing; the LCD holds 24 MB",
                self.buf.len() / 1_000_000
            )));
        }
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

fn bulk_write(ep: &mut nusb::Endpoint<Bulk, Out>, data: Vec<u8>) -> Result<()> {
    ep.submit(data.into());
    ep.wait_next_complete(Duration::from_secs(5))
        .context("LCD upload timed out")?
        .status?;
    Ok(())
}

/// Where to put `pages` of data for bucket `index`; None = memory full, wipe and restart.
/// Prefer the old slot, then append as in liquidctl. Before erasing all
/// images, look for a gap left by earlier deletions or smaller replacements.
fn memory_offset(buckets: &[[u8; REPORT]], index: usize, pages: usize) -> Option<[u8; 2]> {
    let field = |b: &[u8; REPORT], at: usize| u16::from_le_bytes([b[at], b[at + 1]]) as usize;
    let current = field(buckets.get(index)?, 17);
    let last = LCD_TOTAL_MEMORY.checked_sub(pages)?;
    let mut used = Vec::new();
    for (i, b) in buckets.iter().enumerate() {
        let size = field(b, 19);
        if i != index && size != 0 {
            let start = field(b, 17);
            used.push((start, start + size));
        }
    }
    // Even when the old size is large enough, another slot may claim part of it.
    if current <= last && used.iter().all(|&(start, end)| current + pages <= start || current >= end) {
        return Some((current as u16).to_le_bytes());
    }
    used.sort_unstable();
    let mut tail = 0;
    let mut gap = None;
    for (start, end) in used {
        if gap.is_none() && tail <= last && tail + pages <= start {
            gap = Some(tail);
        }
        tail = tail.max(end);
    }
    let at = if tail <= last { tail } else { gap? };
    Some((at as u16).to_le_bytes())
}

/// Liquid/pump/fan from the nzxt-kraken3 kernel driver (no USB traffic). The fan channels
/// are mapped by their `fanN_label`: kraken3 names fan1 "Pump speed" and fan2 "Fan speed",
/// while the older nzxt-kraken2 driver (hwmon name "kraken2", which the "kraken" prefix
/// also matches) swaps them and exposes no pwm files — positional reads would show the fan
/// RPM as the pump and 0% duty for both.
#[cfg(target_os = "linux")]
pub fn status() -> Result<Status> {
    let dir = crate::hwmon("kraken")
        .or_else(|| crate::hwmon("z53"))
        .or_else(|| crate::hwmon("x53"))
        .context("nzxt-kraken3 kernel driver not loaded")?;
    let read = |f: &str| -> Option<f32> {
        std::fs::read_to_string(dir.join(f)).ok().and_then(|s| hwmon_value(&s))
    };
    let mut fans: Vec<(String, Option<f32>, Option<f32>)> = Vec::new();
    for (fan, pwm) in [("fan1", "pwm1"), ("fan2", "pwm2")] {
        let label = std::fs::read_to_string(dir.join(format!("{fan}_label"))).unwrap_or_default();
        fans.push((label, read(&format!("{fan}_input")), read(pwm).map(|d| d * 100.0 / 255.0)));
    }
    Ok(map_fans(read("temp1_input").map(|t| t / 1000.0), &fans))
}

/// Assign the (label, rpm, duty) fan channels to pump/fan by their label. With no
/// recognizable label at all, keep kraken3's positional order (fan1 = pump, fan2 = fan).
/// Duty is None when the driver has no pwm file.
#[cfg(target_os = "linux")]
fn map_fans(liquid_c: Option<f32>, fans: &[(String, Option<f32>, Option<f32>)]) -> Status {
    let as_rpm = |r: Option<f32>| r.filter(|r| *r >= 0.0).map(|r| r as u32);
    let mut pump = (None, None);
    let mut fan = (None, None);
    let mut matched = false;
    for (label, rpm, pct) in fans {
        let l = label.trim();
        if l.starts_with("Pump") {
            pump = (as_rpm(*rpm), *pct);
            matched = true;
        } else if l.starts_with("Fan") {
            fan = (as_rpm(*rpm), *pct);
            matched = true;
        }
    }
    if !matched {
        if let Some((_, rpm, pct)) = fans.first() {
            pump = (as_rpm(*rpm), *pct);
        }
        if let Some((_, rpm, pct)) = fans.get(1) {
            fan = (as_rpm(*rpm), *pct);
        }
    }
    Status { liquid_c, pump_rpm: pump.0, pump_pct: pump.1, fan_rpm: fan.0, fan_pct: fan.1 }
}

/// One hwmon reading. `f32::from_str` also accepts "nan"/"inf"; anything unreadable or
/// non-finite is not a reading (None), never a fake 0.0 that would look like a real
/// 0.0 °C / 0 rpm / 0% value.
fn hwmon_value(text: &str) -> Option<f32> {
    text.trim().parse::<f32>().ok().filter(|v| v.is_finite())
}

/// True when the device we opened is still in the device list. The path counts too: a cooler
/// that left and came back between two checks is the same model under a new node, and our
/// handle to the old one is dead. (Linux can't hand the old hidraw number out again while we
/// hold it open. Windows keeps the path for a USB port, so there only the ids tell.)
fn present_in<'a>(mut devs: impl Iterator<Item = (u16, u16, &'a CStr)>, pid: u16, path: &CStr) -> bool {
    devs.any(|(v, p, at)| v == VID && p == pid && at == path)
}

/// `image::open` trusts the file extension, so a PNG or WebP saved as .jpg (browsers and chat
/// apps do that) "can't be opened". Look at the content instead; the extension only decides
/// when the content says nothing.
pub fn open_image(path: &Path) -> image::ImageResult<DynamicImage> {
    image::ImageReader::open(path)?.with_guessed_format()?.decode()
}

/// Does the file hold a GIF, whatever it is called? Same reason as `open_image`.
pub fn is_gif(path: &Path) -> bool {
    use std::io::Read;
    let mut magic = [0u8; 4];
    std::fs::File::open(path).and_then(|mut f| f.read_exact(&mut magic)).is_ok() && &magic == b"GIF8"
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kraken2023_uploads_are_refused_unless_the_firmware_is_known_1x() {
        // 0x300E + firmware 2.x: refused for GIF and image (liquidctl issue #631)
        let gif = upload_gate(0x300E, Some(2), true).unwrap();
        assert!(format!("{gif}").contains("GIF"), "{gif}");
        let img = upload_gate(0x300E, Some(2), false).unwrap();
        assert!(format!("{img}").contains("2.x"), "{img}");
        // 0x300E + unknown firmware (read failed or truncated): refused too — a truncated
        // reply must not read as version 0 and silently allow the broken legacy path
        let unknown = upload_gate(0x300E, None, false).unwrap();
        assert!(format!("{unknown}").contains("unknown"), "{unknown}");
        assert!(upload_gate(0x300E, None, true).is_some());
        // 0x300E + known firmware 1.x: allowed
        assert!(upload_gate(0x300E, Some(1), true).is_none());
        // other models are never gated, whatever the firmware
        assert!(upload_gate(0x300C, Some(2), false).is_none(), "the 2023 Elite is not affected");
        assert!(upload_gate(0x300C, None, true).is_none());
        assert!(upload_gate(0x3012, Some(2), true).is_none(), "the 2024 Elite is not affected");
        // firmware-info reply parsing: [0x11, 0x01] prefix, version at 0x11, needs n >= 0x14
        let mut rep = [0u8; REPORT];
        rep[..2].copy_from_slice(&[0x11, 0x01]);
        rep[0x11] = 2;
        rep[0x12] = 0;
        rep[0x13] = 9;
        assert_eq!(fw_major_from_reply(&rep, REPORT), Some(2));
        assert_eq!(fw_major_from_reply(&rep, 2), None, "a truncated reply must not read as fw 0");
        assert_eq!(fw_major_from_reply(&rep, 0x13), None);
        let mut wrong = [0u8; REPORT];
        wrong[..2].copy_from_slice(&[0x31, 0x01]);
        wrong[0x11] = 2;
        assert_eq!(fw_major_from_reply(&wrong, REPORT), None, "wrong reply prefix");
    }

    #[test]
    fn a_refused_command_is_an_error_not_a_silent_success() {
        // byte 14 != 1 means the device refused; the old code threw the bool away and
        // reported Ok, so the UI said "Showing liquid temperature" while the LCD kept the
        // old image and settings forgot it
        assert!(ensure_taken(Ok(true), "switch to liquid mode").is_ok());
        let e = ensure_taken(Ok(false), "switch to liquid mode").unwrap_err();
        assert!(format!("{e:#}").contains("switch to liquid mode"), "{e:#}");
        let e = ensure_taken(Ok(false), "free LCD memory slot 3").unwrap_err();
        assert!(format!("{e:#}").contains("free LCD memory slot 3"), "{e:#}");
        // a transport error propagates as itself
        let e = ensure_taken(Err(anyhow::anyhow!("usb gone")), "switch to liquid mode").unwrap_err();
        assert!(format!("{e:#}").contains("usb gone"), "{e:#}");
    }

    fn bucket(off: u16, size: u16) -> [u8; REPORT] {
        let mut b = [0u8; REPORT];
        b[17..19].copy_from_slice(&off.to_le_bytes());
        b[19..21].copy_from_slice(&size.to_le_bytes());
        b
    }

    #[test]
    fn full_lcd_skips_a_refused_slot_and_reuses_only_the_next_one() {
        let buckets: Vec<_> = (0..16).map(|i| bucket(i * 100, 100)).collect();
        let mut calls = Vec::new();
        let mut wiped = false;
        let index = prepare_bucket(&buckets, &mut wiped, |i| {
            calls.push(i);
            Ok(i != 0)
        }).unwrap();
        assert_eq!(calls, [0, 1, 1]);
        assert!(wiped);
        assert_eq!(index, 1);
        assert_eq!(memory_offset(&buckets, index as usize, 100), Some(100u16.to_le_bytes()));
    }

    #[test]
    fn refused_empty_slots_are_tried_before_any_stored_image() {
        let mut buckets = [bucket(0, 100); 16];
        buckets[2] = [0; REPORT];
        buckets[8] = [0; REPORT];
        let mut calls = Vec::new();
        let mut wiped = false;
        let index = prepare_bucket(&buckets, &mut wiped, |i| {
            calls.push(i);
            Ok(i != 2)
        }).unwrap();
        assert_eq!(index, 8);
        assert_eq!(calls, [2, 8]);
        assert!(!wiped);

        calls.clear();
        let index = prepare_bucket(&buckets, &mut wiped, |i| {
            calls.push(i);
            Ok(i == 0)
        }).unwrap();
        assert_eq!(index, 0);
        assert_eq!(calls, [2, 8, 0, 0]);
        assert!(wiped);
    }

    #[test]
    fn a_lost_delete_reply_stops_the_search() {
        for filled in [false, true] {
            let buckets = [bucket(0, if filled { 100 } else { 0 }); 16];
            let mut wiped = false;
            let mut calls = Vec::new();
            let err = prepare_bucket(&buckets, &mut wiped, |i| {
                calls.push(i);
                bail!("lost reply")
            }).unwrap_err();
            assert_eq!(err.to_string(), "lost reply");
            assert_eq!(calls, [0]);
            assert_eq!(wiped, filled);
        }
    }

    #[test]
    fn all_slots_refused_leaves_the_lcd_intact() {
        let mut calls = Vec::new();
        let mut wiped = false;
        let err = prepare_bucket(&[bucket(0, 100); 16], &mut wiped, |i| {
            calls.push(i);
            Ok(false)
        }).unwrap_err();
        assert_eq!(calls, (0..16).collect::<Vec<_>>());
        assert!(!wiped);
        assert!(err.to_string().contains("refused every LCD memory slot"));
    }

    #[test]
    fn refused_second_delete_never_replaces_another_image() {
        let mut calls = Vec::new();
        let mut wiped = false;
        let result = prepare_bucket(&[bucket(0, 100); 16], &mut wiped, |i| {
            calls.push(i);
            Ok(calls.len() == 1)
        });
        assert!(result.is_err());
        assert_eq!(calls, [0, 0]);
        assert!(wiped);
    }

    #[test]
    fn offsets_match_liquidctl() {
        let empty = vec![[0u8; REPORT]; 16];
        // empty memory: write at 0
        assert_eq!(memory_offset(&empty, 0, 1600), Some([0, 0]));
        // fits in the bucket's current space: reuse it
        let mut b = empty.clone();
        b[2] = bucket(5000, 2000);
        assert_eq!(memory_offset(&b, 2, 1600), Some(5000u16.to_le_bytes()));
        // too big and another bucket sits right after: append after max used
        b[3] = bucket(6000, 1000);
        assert_eq!(memory_offset(&b, 2, 3000), Some(7000u16.to_le_bytes()));
        // memory full: None (caller wipes all buckets)
        b[4] = bucket(7000, 17000);
        b[1] = bucket(0, 6000);
        assert_eq!(memory_offset(&b, 2, 3000), None);
        // a bucket below that ends before ours is not an overlap: reuse the slot
        let mut c = empty.clone();
        c[0] = bucket(0, 1000);
        c[2] = bucket(5000, 100);
        assert_eq!(memory_offset(&c, 2, 1600), Some(5000u16.to_le_bytes()));
        // If the old slot would run past the end, use the space after bucket 0.
        c[2] = bucket(24000, 100);
        assert_eq!(memory_offset(&c, 2, 400), Some(1000u16.to_le_bytes()));
    }

    #[test]
    fn fragmented_lcd_memory_does_not_need_a_wipe() {
        let mut b = vec![[0u8; REPORT]; 16];
        b[1] = bucket(0, 1000);
        b[2] = bucket(2500, 21000);
        assert_eq!(memory_offset(&b, 0, 1500), Some(1000u16.to_le_bytes()));
        assert_eq!(memory_offset(&b, 0, 1501), None);
    }

    #[test]
    fn reusing_a_large_slot_cannot_overwrite_a_neighbour() {
        let b = [bucket(0, 2000), bucket(1000, 2000)];
        assert_eq!(memory_offset(&b, 0, 1500), Some(3000u16.to_le_bytes()));
    }

    #[test]
    fn offset_boundaries() {
        let empty = vec![[0u8; REPORT]; 16];
        // a bucket ending exactly where ours starts is not an overlap: reuse the slot
        let mut b = empty.clone();
        b[0] = bucket(0, 5000);
        b[2] = bucket(5000, 100);
        assert_eq!(memory_offset(&b, 2, 1600), Some(5000u16.to_le_bytes()));
        // a bucket starting exactly where our upload would end is not an overlap either
        let mut c = empty.clone();
        c[2] = bucket(5000, 1000);
        c[3] = bucket(6600, 100);
        assert_eq!(memory_offset(&c, 2, 1600), Some(5000u16.to_le_bytes()));
        // ...but starting one page earlier overlaps: append after the last used byte
        c[3] = bucket(6599, 100);
        assert_eq!(memory_offset(&c, 2, 1600), Some(6699u16.to_le_bytes()));
        // An exact fit at the end needs no wipe.
        let mut d = empty.clone();
        d[1] = bucket(0, (LCD_TOTAL_MEMORY - 320) as u16);
        d[2] = bucket(12000, 100);
        assert_eq!(memory_offset(&d, 2, 320), Some(((LCD_TOTAL_MEMORY - 320) as u16).to_le_bytes()));
        // ...while with no overlap the slot is reused even at the exact end of memory
        let mut e = empty.clone();
        e[1] = bucket(0, (LCD_TOTAL_MEMORY - 320) as u16);
        e[2] = bucket((LCD_TOTAL_MEMORY - 320) as u16, 0);
        assert_eq!(memory_offset(&e, 2, 320), Some(((LCD_TOTAL_MEMORY - 320) as u16).to_le_bytes()));
    }

    #[test]
    fn offset_edges_last_bucket_and_zero_pages() {
        let empty = vec![[0u8; REPORT]; 16];
        // zero pages reuse the slot's own offset (an upload is never 0 pages, but
        // the math must not panic or wrap)
        assert_eq!(memory_offset(&empty, 0, 0), Some([0, 0]));
        // the LAST bucket as the write target: its own space is reused
        let mut b = empty.clone();
        b[15] = bucket(20000, 1000);
        assert_eq!(memory_offset(&b, 15, 500), Some(20000u16.to_le_bytes()));
        // too big for the slot with an overlapping bucket in the way: append after
        // the last used byte
        let mut c = empty.clone();
        c[15] = bucket(0, 100);
        c[5] = bucket(50, 100);
        assert_eq!(memory_offset(&c, 15, 200), Some(150u16.to_le_bytes()));
    }

    #[test]
    fn a_broken_angle_reaches_the_lcd_as_a_normal_rotation() {
        // a corrupt settings.json can hold a non-finite lcd_angle (JSON has no NaN, but an
        // overflow like 1e999 parses to infinity): it must count as no rotation instead of
        // feeding NaN into the rotation and uploading a black screen
        let img = RgbaImage::from_pixel(64, 64, image::Rgba([255, 0, 0, 255]));
        let plain = prepared(img.clone(), 32, 0.0);
        assert!(prepared(img.clone(), 32, f32::NAN) == plain, "NaN counts as no rotation");
        assert!(prepared(img.clone(), 32, f32::INFINITY) == plain, "infinity counts as no rotation");
        // whole turns and overshoot wrap into range, like the UI slider's ±180°
        assert!(prepared(img.clone(), 32, 360.0) == plain);
        assert!(prepared(img.clone(), 32, 390.0) == prepared(img.clone(), 32, 30.0));
        assert!(prepared(img.clone(), 32, -90.0) == prepared(img.clone(), 32, 270.0));
    }

    /// Encode `frames` as a real GIF in memory (GifEncoder writes a correct header).
    fn encode_gif(frames: &[(u32, u32, image::Rgba<u8>)]) -> Vec<u8> {
        use image::codecs::gif::GifEncoder;
        let mut out = Vec::new();
        let mut enc = GifEncoder::new_with_speed(&mut out, 10);
        for (w, h, px) in frames {
            let img = RgbaImage::from_pixel(*w, *h, *px);
            enc.encode_frame(image::Frame::from_parts(img, 0, 0, image::Delay::from_numer_denom_ms(100, 1)))
                .unwrap();
        }
        drop(enc); // end the borrow of `out` before returning it
        out
    }

    /// Overwrite the logical screen size in a GIF header (bytes 6..10, u16 LE each).
    fn with_logical_screen(mut gif: Vec<u8>, w: u16, h: u16) -> Vec<u8> {
        gif[6..8].copy_from_slice(&w.to_le_bytes());
        gif[8..10].copy_from_slice(&h.to_le_bytes());
        gif
    }

    #[test]
    fn a_crafted_gif_header_fails_cleanly_instead_of_allocating_gigabytes() {
        // a 1×1 GIF whose header claims a 65535×65535 logical screen: with no decoder
        // limits the frame iterator would allocate ~17 GB (65535²·4) and abort the process
        let dir = std::env::temp_dir().join(format!("rig-hub-test-gif-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("crafted.gif");
        let gif = with_logical_screen(encode_gif(&[(1, 1, image::Rgba([255, 0, 0, 255]))]), 0xFFFF, 0xFFFF);
        assert!(gif.len() < 100, "the crafted file stays tiny: {} bytes", gif.len());
        std::fs::write(&p, &gif).unwrap();
        let e = gif_for_lcd(&p, 64, 0.0).unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("limit"), "a clean limit error, got: {msg}");
        // just past the accepted side is rejected; exactly at it still decodes
        let small = encode_gif(&[(2, 2, image::Rgba([0, 255, 0, 255]))]);
        std::fs::write(&p, with_logical_screen(small.clone(), MAX_GIF_SIDE as u16 + 1, 10)).unwrap();
        assert!(gif_for_lcd(&p, 64, 0.0).is_err(), "over the side cap");
        std::fs::write(&p, with_logical_screen(small, MAX_GIF_SIDE as u16, 10)).unwrap();
        assert!(gif_for_lcd(&p, 64, 0.0).is_ok(), "at the side cap");
        // an extreme aspect inside the side cap (1×1 frame, 4096×1 logical screen) passes
        // the decoder limits; the resize must not explode into a ~6.7 GB intermediate
        std::fs::write(&p, with_logical_screen(encode_gif(&[(1, 1, image::Rgba([255, 0, 0, 255]))]), MAX_GIF_SIDE as u16, 1)).unwrap();
        let out = gif_for_lcd(&p, 64, 0.0).expect("an extreme-aspect GIF at the side cap encodes fine");
        assert!(!out.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepared_crops_before_resizing_so_wide_frames_stay_small() {
        // resize_to_fill would scale this 4096×1 frame up to 2,621,440×640 (~6.7 GB RGBA)
        // before cropping; crop-first keeps every intermediate at min(w, h)²
        let img = RgbaImage::from_pixel(MAX_GIF_SIDE, 1, image::Rgba([9, 8, 7, 255]));
        let out = prepared(img, 64, 0.0);
        assert_eq!((out.width(), out.height()), (64, 64));
        let img = RgbaImage::from_pixel(1, MAX_GIF_SIDE, image::Rgba([9, 8, 7, 255]));
        let out = prepared(img, 64, 0.0);
        assert_eq!((out.width(), out.height()), (64, 64));
    }

    #[test]
    fn a_small_gif_round_trips_through_gif_for_lcd() {
        use image::AnimationDecoder;
        use image::ImageDecoder;
        use image::codecs::gif::GifDecoder;
        let dir = std::env::temp_dir().join(format!("rig-hub-test-gif2-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("small.gif");
        std::fs::write(
            &p,
            encode_gif(&[(4, 3, image::Rgba([200, 100, 50, 255])), (5, 2, image::Rgba([10, 20, 30, 255]))]),
        )
        .unwrap();
        let out = gif_for_lcd(&p, 32, 0.0).expect("a small GIF encodes fine");
        // what came out is a valid GIF with both frames, resized to the LCD side
        let mut dec = GifDecoder::new(std::io::BufReader::new(std::io::Cursor::new(&out))).unwrap();
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(MAX_GIF_SIDE);
        limits.max_image_height = Some(MAX_GIF_SIDE);
        dec.set_limits(limits).unwrap();
        let frames: Vec<_> = dec.into_frames().collect::<Result<_, _>>().unwrap();
        assert_eq!(frames.len(), 2);
        for f in &frames {
            assert_eq!(f.buffer().dimensions(), (32, 32), "every frame is resized to the LCD side");
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gif_with_no_frames_is_refused() {
        // header + trailer only: the encoder writes nothing, and an empty upload must not
        // be reported as "LCD updated"
        let dir = std::env::temp_dir().join(format!("rig-hub-test-gif0-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("empty.gif");
        // a GIF the encoder itself writes with no frames (header + trailer)
        std::fs::write(&p, encode_gif(&[])).unwrap();
        assert!(gif_for_lcd(&p, 32, 0.0).is_err(), "an empty GIF must not upload");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_gif_with_too_many_frames_fails_up_front() {
        // each frame is resized, rotated and quantized, so a long GIF would keep the cooler
        // worker busy for minutes with no cancel; past the cap the upload fails instead
        let dir = std::env::temp_dir().join(format!("rig-hub-test-gif3-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let p = dir.join("long.gif");
        let frames: Vec<(u32, u32, image::Rgba<u8>)> =
            (0..MAX_GIF_FRAMES + 1).map(|_| (2, 2, image::Rgba([1, 2, 3, 255]))).collect();
        std::fs::write(&p, encode_gif(&frames)).unwrap();
        let e = gif_for_lcd(&p, 64, 0.0).unwrap_err();
        let msg = format!("{e:#}");
        assert!(msg.contains("frames"), "a clear frame-count error, got: {msg}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn lcd_models_cover_the_2023_and_2024_krakens() {
        // liquidctl drives the 2023 models with the same protocol/class as the 2024 ones
        let side = |pid: u16| MODELS.iter().find(|m| m.0 == pid).map(|m| (m.1, m.2));
        assert_eq!(side(0x3008), Some(("NZXT Kraken Z", 320)));
        assert_eq!(side(0x300C), Some(("NZXT Kraken 2023 Elite", 640)));
        assert_eq!(side(0x300E), Some(("NZXT Kraken 2023", 240)));
        assert_eq!(side(0x3012), Some(("NZXT Kraken Elite (2024)", 640)));
        assert_eq!(side(0x3014), Some(("NZXT Kraken Plus (2024)", 240)));
        assert!(side(0x2007).is_none(), "the X series has no LCD");
    }

    #[test]
    fn hwmon_readings_reject_non_finite() {
        // f32::from_str also accepts "nan"/"inf"; a NaN liquid temperature or pump duty
        // would reach the tray, the widget and the UI as "NaN °C" / "NaN%"
        assert_eq!(hwmon_value("  45000\n"), Some(45000.0));
        assert_eq!(hwmon_value("-12000"), Some(-12000.0), "a sub-zero coolant temp is a real reading");
        // anything unreadable or non-finite is not a reading, never a fake 0.0
        assert_eq!(hwmon_value(""), None);
        assert_eq!(hwmon_value("garbage"), None);
        assert_eq!(hwmon_value("nan"), None, "NaN is not a reading");
        assert_eq!(hwmon_value("inf"), None, "an overflow is not a reading");
        assert_eq!(hwmon_value("-inf"), None);
        assert_eq!(hwmon_value("1e999"), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn fan_channels_are_mapped_by_label_not_position() {
        // kraken3: fan1 = "Pump speed", fan2 = "Fan speed"
        let s = map_fans(
            Some(31.0),
            &[("Pump speed".into(), Some(2100.0), Some(60.0)), ("Fan speed".into(), Some(900.0), Some(40.0))],
        );
        assert_eq!((s.liquid_c, s.pump_rpm, s.pump_pct, s.fan_rpm, s.fan_pct), (Some(31.0), Some(2100), Some(60.0), Some(900), Some(40.0)));
        // the older kraken2 driver swaps the labels and has no pwm files: no 0% duty
        let s = map_fans(Some(31.0), &[("Fans".into(), Some(900.0), None), ("Pump".into(), Some(2100.0), None)]);
        assert_eq!((s.pump_rpm, s.pump_pct, s.fan_rpm, s.fan_pct), (Some(2100), None, Some(900), None));
        // no labels at all: kraken3's positional order (fan1 = pump)
        let s = map_fans(None, &[("".into(), Some(2100.0), Some(60.0)), ("".into(), Some(900.0), Some(40.0))]);
        assert_eq!((s.liquid_c, s.pump_rpm, s.fan_rpm), (None, Some(2100), Some(900)));
        // unreadable channels are unknown, not zero
        let s = map_fans(None, &[("Pump speed".into(), None, None), ("Fan speed".into(), None, None)]);
        assert_eq!((s.pump_rpm, s.pump_pct, s.fan_rpm, s.fan_pct), (None, None, None, None));
    }

    #[test]
    fn present_in_matches_our_vid_and_pid_only() {
        let (a, b) = (c"/dev/hidraw1", c"/dev/hidraw2");
        let devs = [(VID, 0x3012u16, a), (0x046D, 0xC08B, b), (VID, 0x3008, b)];
        assert!(present_in(devs.iter().copied(), 0x3012, a));
        assert!(present_in(devs.iter().copied(), 0x3008, b));
        assert!(!present_in(devs.iter().copied(), 0x3014, a), "another NZXT pid is not ours");
        assert!(!present_in(devs.iter().copied(), 0xC08B, b), "another vendor is not ours");
        assert!(!present_in(std::iter::empty(), 0x3012, a));
    }

    #[test]
    fn a_cooler_that_came_back_as_a_new_device_node_is_not_the_one_we_opened() {
        // unplugged and replugged (or reset on resume) between two checks: the model is on the
        // bus, but our handle is dead and the next upload would fail
        let devs = [(VID, 0x3012u16, c"/dev/hidraw7")];
        assert!(!present_in(devs.iter().copied(), 0x3012, c"/dev/hidraw3"));
    }

    #[test]
    fn images_are_read_by_content_not_by_file_name() {
        let dir = std::env::temp_dir().join(format!("rig-hub-test-names-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // browsers and chat apps save PNG or WebP data as .jpg all the time
        let p = dir.join("actually-png.jpg");
        RgbaImage::from_pixel(4, 4, image::Rgba([1, 2, 3, 255])).save_with_format(&p, image::ImageFormat::Png).unwrap();
        assert_eq!(open_image(&p).expect("a PNG named .jpg opens").width(), 4);
        assert!(!is_gif(&p));
        // an animated GIF under another name must still take the GIF path, and the reverse
        let gif = dir.join("actually-gif.png");
        std::fs::write(&gif, encode_gif(&[(2, 2, image::Rgba([0, 255, 0, 255]))])).unwrap();
        assert!(is_gif(&gif));
        let png = dir.join("actually-png.gif");
        std::fs::copy(&p, &png).unwrap();
        assert!(!is_gif(&png));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn transparent_pixels_reach_the_lcd_as_black_not_as_their_hidden_color() {
        // the LCD has no alpha: a logo on a transparent (but white underneath) background
        // showed up on a white square, while the preview drew it on black
        let img = RgbaImage::from_pixel(8, 8, image::Rgba([255, 255, 255, 0]));
        assert!(prepared(img, 4, 0.0).pixels().all(|p| p.0 == [0, 0, 0, 255]));
        let half = RgbaImage::from_pixel(8, 8, image::Rgba([200, 100, 0, 128]));
        assert!(prepared(half, 4, 0.0).pixels().all(|p| p.0 == [100, 50, 0, 255]));
    }

    #[test]
    fn memory_offset_out_of_range_index_is_none_not_a_panic() {
        // the bucket table comes from the device; an index past its end must read as
        // "no space" (None), never panic
        let empty = vec![[0u8; REPORT]; 16];
        assert_eq!(memory_offset(&empty, 16, 10), None);
        assert_eq!(memory_offset(&empty, usize::MAX, 10), None);
        assert_eq!(memory_offset(&[], 0, 10), None);
    }

    #[test]
    fn memory_offset_huge_page_count_does_not_overflow() {
        // a garbage/corrupt page count must not overflow the offset math in a debug build
        let empty = vec![[0u8; REPORT]; 16];
        assert_eq!(memory_offset(&empty, 0, usize::MAX), None);
        let mut b = empty.clone();
        b[2] = bucket(5000, 100);
        assert_eq!(memory_offset(&b, 2, usize::MAX), None);
    }

    #[test]
    fn memory_offset_reuse_never_runs_past_the_end_of_lcd_memory() {
        // a bucket table claiming space past the end of the LCD's 24 MB: reusing that
        // slot would write past the end, so the offset must stay inside the memory
        let empty = vec![[0u8; REPORT]; 16];
        let mut b = empty.clone();
        b[2] = bucket(24000, 1000); // claims pages 24000..25000, past the 24320-page end
        let off = memory_offset(&b, 2, 1000);
        if let Some(off) = off {
            let at = u16::from_le_bytes(off) as usize;
            assert!(at + 1000 <= LCD_TOTAL_MEMORY, "offset {at} + 1000 pages runs past {LCD_TOTAL_MEMORY}");
        }
        // a bucket fully inside the memory is still reused as before
        let mut c = empty.clone();
        c[2] = bucket(24000, 320);
        assert_eq!(memory_offset(&c, 2, 320), Some(24000u16.to_le_bytes()));
    }
}

#[cfg(test)]
mod prop_tests {
    use super::*;
    use proptest::prelude::*;

    fn any_bucket() -> impl Strategy<Value = [u8; REPORT]> {
        proptest::collection::vec(any::<u8>(), REPORT).prop_map(|v| {
            let mut b = [0u8; REPORT];
            b.copy_from_slice(&v);
            b
        })
    }

    proptest! {
        #[test]
        fn memory_offset_never_panics_on_any_bucket_table(
            buckets in proptest::collection::vec(any_bucket(), 16..=16),
            index in any::<usize>(),
            pages in any::<usize>(),
        ) {
            let _ = memory_offset(&buckets, index, pages);
        }

        #[test]
        fn memory_offset_never_points_past_lcd_memory(
            buckets in proptest::collection::vec(any_bucket(), 16..=16),
            index in 0..16usize,
            pages in 0..1_000_000usize,
        ) {
            if let Some(off) = memory_offset(&buckets, index, pages) {
                let at = u16::from_le_bytes(off) as usize;
                prop_assert!(at + pages <= LCD_TOTAL_MEMORY, "offset {} + {} pages runs past {}", at, pages, LCD_TOTAL_MEMORY);
            }
        }

        #[test]
        fn hwmon_value_is_never_a_non_finite_reading(s in any::<String>()) {
            prop_assert!(hwmon_value(&s).is_none_or(|v| v.is_finite()), "{:?} gave {:?}", s, hwmon_value(&s));
        }

        #[test]
        fn prepared_never_panics_and_fills_the_lcd_side(
            side in 1u32..=256,
            angle in any::<f32>(),
            w in 1u32..=32,
            h in 1u32..=32,
        ) {
            let img = RgbaImage::from_pixel(w, h, image::Rgba([9, 8, 7, 255]));
            let out = prepared(img, side, angle);
            prop_assert_eq!((out.width(), out.height()), (side, side));
        }

        #[test]
        fn a_non_finite_angle_uploads_like_no_rotation(
            side in 1u32..=64,
            w in 1u32..=16,
            h in 1u32..=16,
        ) {
            let img = RgbaImage::from_pixel(w, h, image::Rgba([200, 100, 50, 255]));
            let plain = prepared(img.clone(), side, 0.0);
            prop_assert_eq!(prepared(img.clone(), side, f32::NAN), plain.clone());
            prop_assert_eq!(prepared(img.clone(), side, f32::INFINITY), plain.clone());
            prop_assert_eq!(prepared(img, side, f32::NEG_INFINITY), plain);
        }
    }
}
