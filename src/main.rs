use std::env;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;
use std::time::Duration;

// Default emerald color read directly from RAM stick 0 (0x71)
const DEFAULT_COLOR: Rgb = Rgb {
    r: 0x0A,
    g: 0x4C,
    b: 0x0A,
};

// Linux kernel ioctl / flock constants (x86_64)
const I2C_TARGET_ADDR_IOCTL: u64 = 0x0703;
const I2C_SMBUS: u64 = 0x0720;
const I2C_SMBUS_WRITE: u8 = 0;
const I2C_SMBUS_READ: u8 = 1;
const I2C_SMBUS_BYTE_DATA: u32 = 2;
const I2C_SMBUS_WORD_DATA: u32 = 3;
const I2C_SMBUS_BLOCK_DATA: u32 = 5;

// _IOC(_IOC_READ|_IOC_WRITE, 'H', 0x06/0x07, 64)
const HIDIOCSFEATURE_64: u64 = 0xC040_4806;
const HIDIOCGFEATURE_64: u64 = 0xC040_4807;

const LOCK_EX: i32 = 2;

// ENE SMBus constants (AUDA0-E6K5-0101 DDR5 DRAM)
const ENE_EXPECTED_NAME: &str = "AUDA0-E6K5-0101";
const ENE_CANDIDATE_ADDRS: [u8; 4] = [0x70, 0x71, 0x72, 0x73];
const ENE_REG_DEVICE_NAME: u16 = 0x1000;
const ENE_REG_CONFIG_LED_COUNT: u16 = 0x1C02;
const ENE_REG_DIRECT: u16 = 0x8020;
const ENE_REG_MODE: u16 = 0x8021;
const ENE_REG_SPEED: u16 = 0x8022;
const ENE_REG_DIRECTION: u16 = 0x8023;
const ENE_REG_APPLY: u16 = 0x80A0;
const ENE_REG_COLORS_DIRECT_V2: u16 = 0x8100;
const ENE_REG_COLORS_EFFECT_V2: u16 = 0x8160;
const ENE_MODE_OFF: u8 = 0;
const ENE_MODE_STATIC: u8 = 1;
const ENE_APPLY_VAL: u8 = 0x01;
const ENE_SAVE_VAL: u8 = 0xAA;

// Gigabyte IT5711 USB HID constants (VID 048D, PID 5711)
const GIGABYTE_REPORT_ID: u8 = 0xCC;
const GIGABYTE_EFFECT_STATIC: u8 = 1;
const GIGABYTE_EFFECT_OFF: u8 = 0;

unsafe extern "C" {
    fn ioctl(fd: i32, request: u64, ...) -> i32;
    fn flock(fd: i32, operation: i32) -> i32;
}

#[repr(C)]
union I2cSmbusData {
    byte: u8,
    word: u16,
    block: [u8; 34],
}

#[repr(C)]
struct I2cSmbusIoctlData {
    read_write: u8,
    command: u8,
    size: u32,
    data: *mut I2cSmbusData,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Rgb {
    r: u8,
    g: u8,
    b: u8,
}

impl Rgb {
    const OFF: Self = Self { r: 0, g: 0, b: 0 };

    fn parse_hex(input: &str) -> Result<Self, String> {
        let s = input.trim().trim_start_matches('#');
        if s.len() != 6 || !s.is_ascii() {
            return Err(format!("invalid hex color '{input}' (expected RRGGBB or #RRGGBB)"));
        }
        let r = u8::from_str_radix(&s[0..2], 16)
            .map_err(|_| format!("invalid hex color '{input}'"))?;
        let g = u8::from_str_radix(&s[2..4], 16)
            .map_err(|_| format!("invalid hex color '{input}'"))?;
        let b = u8::from_str_radix(&s[4..6], 16)
            .map_err(|_| format!("invalid hex color '{input}'"))?;
        Ok(Self { r, g, b })
    }

    fn hex(self) -> String {
        format!("#{:02X}{:02X}{:02X}", self.r, self.g, self.b)
    }
}

struct LockGuard {
    _file: File,
}

fn acquire_lock() -> io::Result<LockGuard> {
    let lock_file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .open("/run/lock/emeraldrgb.lock")
        .or_else(|_| {
            OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .open("/tmp/emeraldrgb.lock")
        })?;
    let rc = unsafe { flock(lock_file.as_raw_fd(), LOCK_EX) };
    if rc != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(LockGuard { _file: lock_file })
}

// ============================================================================
// ENE SMBus DDR5 DRAM Controller
// ============================================================================

struct Smbus {
    path: PathBuf,
    file: File,
}

impl Smbus {
    fn open_i801() -> Result<Self, String> {
        let sys_dir = Path::new("/sys/bus/i2c/devices");
        let entries = fs::read_dir(sys_dir)
            .map_err(|e| format!("failed to read {}: {e}", sys_dir.display()))?;

        let mut candidates: Vec<(String, PathBuf)> = Vec::new();
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if !fname.starts_with("i2c-") {
                continue;
            }
            let name_path = entry.path().join("name");
            if let Ok(name) = fs::read_to_string(&name_path) {
                let trimmed = name.trim();
                if trimmed.starts_with("SMBus I801") {
                    candidates.push((trimmed.to_string(), PathBuf::from("/dev").join(&fname)));
                }
            }
        }
        candidates.sort_by(|a, b| a.1.cmp(&b.1));

        let (_, dev_path) = candidates
            .into_iter()
            .next()
            .ok_or_else(|| "could not find Intel SMBus I801 adapter under /sys/bus/i2c/devices".to_string())?;

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&dev_path)
            .map_err(|e| format!("failed to open {}: {e}", dev_path.display()))?;

        Ok(Self {
            path: dev_path,
            file,
        })
    }

    fn select_target(&self, addr: u8) -> io::Result<()> {
        let rc = unsafe { ioctl(self.file.as_raw_fd(), I2C_TARGET_ADDR_IOCTL, addr as u64) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn write_word_data(&self, command: u8, value: u16) -> io::Result<()> {
        let mut data = I2cSmbusData { word: value };
        let mut arg = I2cSmbusIoctlData {
            read_write: I2C_SMBUS_WRITE,
            command,
            size: I2C_SMBUS_WORD_DATA,
            data: &mut data,
        };
        let rc = unsafe { ioctl(self.file.as_raw_fd(), I2C_SMBUS, &mut arg) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn write_byte_data(&self, command: u8, value: u8) -> io::Result<()> {
        let mut data = I2cSmbusData { byte: value };
        let mut arg = I2cSmbusIoctlData {
            read_write: I2C_SMBUS_WRITE,
            command,
            size: I2C_SMBUS_BYTE_DATA,
            data: &mut data,
        };
        let rc = unsafe { ioctl(self.file.as_raw_fd(), I2C_SMBUS, &mut arg) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn write_block_data(&self, command: u8, bytes: &[u8]) -> io::Result<()> {
        let mut block = [0u8; 34];
        block[0] = bytes.len() as u8;
        block[1..1 + bytes.len()].copy_from_slice(bytes);
        let mut data = I2cSmbusData { block };
        let mut arg = I2cSmbusIoctlData {
            read_write: I2C_SMBUS_WRITE,
            command,
            size: I2C_SMBUS_BLOCK_DATA,
            data: &mut data,
        };
        let rc = unsafe { ioctl(self.file.as_raw_fd(), I2C_SMBUS, &mut arg) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn read_byte_data(&self, command: u8) -> io::Result<u8> {
        let mut data = I2cSmbusData { byte: 0 };
        let mut arg = I2cSmbusIoctlData {
            read_write: I2C_SMBUS_READ,
            command,
            size: I2C_SMBUS_BYTE_DATA,
            data: &mut data,
        };
        let rc = unsafe { ioctl(self.file.as_raw_fd(), I2C_SMBUS, &mut arg) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(unsafe { data.byte })
        }
    }

    fn ene_read_reg_once(&self, reg: u16) -> io::Result<u8> {
        let swapped = reg.swap_bytes();
        self.write_word_data(0x00, swapped)?;
        self.read_byte_data(0x81)
    }

    fn ene_read_reg(&self, reg: u16) -> io::Result<u8> {
        let mut last_err = None;
        for attempt in 0..8 {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(2 * attempt as u64));
            }
            match self.ene_read_reg_once(reg) {
                Ok(v) => return Ok(v),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap())
    }

    fn ene_write_reg(&self, reg: u16, val: u8) -> io::Result<()> {
        let swapped = reg.swap_bytes();
        let mut last_err = None;
        for attempt in 0..8 {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(2 * attempt as u64));
            }
            match self
                .write_word_data(0x00, swapped)
                .and_then(|_| self.write_byte_data(0x01, val))
            {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap())
    }

    fn ene_write_rgb_triplet(&self, reg: u16, rgb: Rgb) -> io::Result<()> {
        // ENE byte order is [R, B, G]
        let payload = [rgb.r, rgb.b, rgb.g];
        let swapped = reg.swap_bytes();
        let mut last_err = None;
        for attempt in 0..8 {
            if attempt > 0 {
                thread::sleep(Duration::from_millis(2 * attempt as u64));
            }
            let res = self.write_word_data(0x00, swapped).and_then(|_| {
                self.write_block_data(0x03, &payload).or_else(|_| {
                    for &b in &payload {
                        self.write_byte_data(0x01, b)?;
                    }
                    Ok(())
                })
            });
            match res {
                Ok(()) => return Ok(()),
                Err(e) => last_err = Some(e),
            }
        }
        Err(last_err.unwrap())
    }
}

#[derive(Debug)]
struct EneStickState {
    addr: u8,
    name: String,
    led_count: u8,
    direct: u8,
    mode: u8,
    direct_colors: Vec<Rgb>,
    effect_colors: Vec<Rgb>,
}

fn ene_mode_name(direct: u8, mode: u8) -> &'static str {
    if direct != 0 {
        return "Direct";
    }
    match mode {
        0 => "Off",
        1 => "Static",
        2 => "Breathing",
        3 => "Flashing",
        4 => "Spectrum Cycle",
        5 => "Rainbow",
        6 => "Rainbow Breathing",
        7 => "Chase Fade",
        8 => "Rainbow Chase Fade",
        9 => "Chase",
        10 => "Rainbow Chase",
        11 => "Wave",
        12 => "Rainbow Pulse",
        13 => "Random Flicker",
        14 => "Double Fade",
        _ => "Unknown",
    }
}

fn probe_ene_stick(bus: &Smbus, addr: u8, read_direct_colors: bool) -> Option<EneStickState> {
    if bus.select_target(addr).is_err() {
        return None;
    }

    // Fast presence check: don't spin retrying empty DIMM slots (ENXIO = 6)
    let first = match bus.ene_read_reg_once(ENE_REG_DEVICE_NAME) {
        Ok(b) => b,
        Err(e) if e.raw_os_error() == Some(6) => return None,
        Err(_) => bus.ene_read_reg(ENE_REG_DEVICE_NAME).ok()?,
    };
    if first != b'A' {
        return None;
    }

    let mut name_bytes = [0u8; 16];
    name_bytes[0] = first;
    for i in 1..16 {
        name_bytes[i] = bus.ene_read_reg(ENE_REG_DEVICE_NAME + i as u16).ok()?;
    }
    let nul = name_bytes.iter().position(|&b| b == 0).unwrap_or(16);
    let name = String::from_utf8_lossy(&name_bytes[..nul]).into_owned();
    if name != ENE_EXPECTED_NAME {
        return None;
    }

    let led_count = bus.ene_read_reg(ENE_REG_CONFIG_LED_COUNT).ok()?;
    if led_count == 0 || led_count > 16 {
        return None;
    }

    let direct = bus.ene_read_reg(ENE_REG_DIRECT).ok()?;
    let mode = bus.ene_read_reg(ENE_REG_MODE).ok()?;

    let mut direct_colors = Vec::new();
    if read_direct_colors {
        direct_colors.reserve(led_count as usize);
        for i in 0..led_count as u16 {
            let r = bus.ene_read_reg(ENE_REG_COLORS_DIRECT_V2 + 3 * i).ok()?;
            let b = bus.ene_read_reg(ENE_REG_COLORS_DIRECT_V2 + 3 * i + 1).ok()?;
            let g = bus.ene_read_reg(ENE_REG_COLORS_DIRECT_V2 + 3 * i + 2).ok()?;
            direct_colors.push(Rgb { r, g, b });
        }
    }

    let mut effect_colors = Vec::with_capacity(led_count as usize);
    for i in 0..led_count as u16 {
        let er = bus.ene_read_reg(ENE_REG_COLORS_EFFECT_V2 + 3 * i).ok()?;
        let eb = bus.ene_read_reg(ENE_REG_COLORS_EFFECT_V2 + 3 * i + 1).ok()?;
        let eg = bus.ene_read_reg(ENE_REG_COLORS_EFFECT_V2 + 3 * i + 2).ok()?;
        effect_colors.push(Rgb {
            r: er,
            g: eg,
            b: eb,
        });
    }

    Some(EneStickState {
        addr,
        name,
        led_count,
        direct,
        mode,
        direct_colors,
        effect_colors,
    })
}

fn discover_ene_sticks(bus: &Smbus, read_direct_colors: bool) -> Vec<EneStickState> {
    let mut sticks = Vec::new();
    for &addr in &ENE_CANDIDATE_ADDRS {
        if let Some(st) = probe_ene_stick(bus, addr, read_direct_colors) {
            sticks.push(st);
        }
    }
    sticks
}

fn stick_matches_static(st: &EneStickState, target: Rgb, off: bool) -> bool {
    if off {
        return st.direct == 0 && st.mode == ENE_MODE_OFF;
    }
    st.direct == 0
        && st.mode == ENE_MODE_STATIC
        && st.effect_colors.iter().all(|&c| c == target)
}

fn apply_ene_stick(
    bus: &Smbus,
    addr: u8,
    led_count: u8,
    color: Rgb,
    off: bool,
    save_flash: bool,
) -> Result<(), String> {
    bus.select_target(addr)
        .map_err(|e| format!("failed to select SMBus target 0x{addr:02X}: {e}"))?;

    for attempt in 1..=5 {
        if attempt > 1 {
            thread::sleep(Duration::from_millis(15 * attempt));
        }

        let write_result = (|| -> io::Result<()> {
            if !off {
                // Write effect + direct colors first so switching out of Direct/Rainbow never flashes stale colors
                for i in 0..led_count as u16 {
                    bus.ene_write_rgb_triplet(ENE_REG_COLORS_EFFECT_V2 + 3 * i, color)?;
                    bus.ene_write_rgb_triplet(ENE_REG_COLORS_DIRECT_V2 + 3 * i, color)?;
                }
            }
            let target_mode = if off { ENE_MODE_OFF } else { ENE_MODE_STATIC };
            bus.ene_write_reg(ENE_REG_MODE, target_mode)?;
            bus.ene_write_reg(ENE_REG_SPEED, 0)?;
            bus.ene_write_reg(ENE_REG_DIRECTION, 0)?;
            bus.ene_write_reg(ENE_REG_DIRECT, 0)?;
            bus.ene_write_reg(ENE_REG_APPLY, ENE_APPLY_VAL)?;
            Ok(())
        })();

        if let Err(e) = write_result {
            if attempt == 5 {
                return Err(format!("SMBus write failed for 0x{addr:02X}: {e}"));
            }
            continue;
        }

        // Read-back verification of volatile state
        thread::sleep(Duration::from_millis(5));
        if let Some(verified) = probe_ene_stick(bus, addr, false) {
            if stick_matches_static(&verified, color, off) {
                if save_flash {
                    // Flash commit (0xAA) takes ~100-250ms during which the MCU ignores SMBus
                    bus.ene_write_reg(ENE_REG_APPLY, ENE_SAVE_VAL)
                        .map_err(|e| format!("SMBus flash save failed for 0x{addr:02X}: {e}"))?;
                    thread::sleep(Duration::from_millis(250));
                }
                return Ok(());
            }
        }
    }

    Err(format!(
        "ENE DRAM at 0x{addr:02X} failed read-back verification after 5 attempts"
    ))
}

// ============================================================================
// Gigabyte IT5711 USB HID Controller (048D:5711)
// ============================================================================

struct GigabyteIt5711 {
    path: PathBuf,
    file: File,
    product: String,
    fw_version: String,
    chip_id: u32,
    support_cmd_flag: u8,
}

impl GigabyteIt5711 {
    fn open() -> Result<Self, String> {
        let sys_dir = Path::new("/sys/class/hidraw");
        let entries = fs::read_dir(sys_dir)
            .map_err(|e| format!("failed to read {}: {e}", sys_dir.display()))?;

        let mut matched_path: Option<PathBuf> = None;
        for entry in entries.flatten() {
            let fname = entry.file_name().to_string_lossy().into_owned();
            if !fname.starts_with("hidraw") {
                continue;
            }
            let dev_dir = entry.path().join("device");
            let uevent = match fs::read_to_string(dev_dir.join("uevent")) {
                Ok(s) => s,
                Err(_) => continue,
            };
            if !uevent.contains("HID_ID=0003:0000048D:00005711") {
                continue;
            }
            // Distinguish vendor RGB interface (usage page 0xFF89, report ID 0xCC) from LampArray (0x59)
            let desc = match fs::read(dev_dir.join("report_descriptor")) {
                Ok(d) => d,
                Err(_) => continue,
            };
            if desc.windows(3).any(|w| w == [0x06, 0x89, 0xFF])
                && desc.windows(2).any(|w| w == [0x85, 0xCC])
            {
                matched_path = Some(PathBuf::from("/dev").join(fname));
                break;
            }
        }

        let path = matched_path.ok_or_else(|| {
            "could not find Gigabyte IT5711 HID interface (048D:5711, usage page 0xFF89)".to_string()
        })?;

        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| format!("failed to open {}: {e}", path.display()))?;

        let mut dev = Self {
            path,
            file,
            product: String::new(),
            fw_version: String::new(),
            chip_id: 0,
            support_cmd_flag: 0,
        };
        dev.refresh_info()?;
        Ok(dev)
    }

    fn send_feature(&self, buf: &[u8; 64]) -> io::Result<()> {
        let mut copy = *buf;
        let rc = unsafe { ioctl(self.file.as_raw_fd(), HIDIOCSFEATURE_64, copy.as_mut_ptr()) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    fn get_feature(&self, report_id: u8) -> io::Result<[u8; 64]> {
        let mut buf = [0u8; 64];
        buf[0] = report_id;
        let rc = unsafe { ioctl(self.file.as_raw_fd(), HIDIOCGFEATURE_64, buf.as_mut_ptr()) };
        if rc < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(buf)
        }
    }

    fn send_cc(&self, a: u8, b: u8, c: u8) -> io::Result<()> {
        let mut buf = [0u8; 64];
        buf[0] = GIGABYTE_REPORT_ID;
        buf[1] = a;
        buf[2] = b;
        buf[3] = c;
        self.send_feature(&buf)
    }

    fn refresh_info(&mut self) -> Result<(), String> {
        self.send_cc(0x60, 0x00, 0x00)
            .map_err(|e| format!("IT5711 info request failed on {}: {e}", self.path.display()))?;
        let resp = self
            .get_feature(GIGABYTE_REPORT_ID)
            .map_err(|e| format!("IT5711 info read failed on {}: {e}", self.path.display()))?;

        let fw = u32::from_le_bytes([resp[4], resp[5], resp[6], resp[7]]);
        self.fw_version = format!(
            "{}.{}.{}.{}",
            fw & 0xFF,
            (fw >> 8) & 0xFF,
            (fw >> 16) & 0xFF,
            (fw >> 24) & 0xFF
        );
        self.support_cmd_flag = resp[11];
        let prod_slice = &resp[12..40];
        let nul = prod_slice.iter().position(|&b| b == 0).unwrap_or(28);
        self.product = String::from_utf8_lossy(&prod_slice[..nul]).into_owned();
        self.chip_id = u32::from_le_bytes([resp[56], resp[57], resp[58], resp[59]]);
        Ok(())
    }

    fn apply_static(&self, color: Rgb, brightness: u8, off: bool, save_flash: bool) -> Result<(), String> {
        // Disable Windows LampArray if firmware supports it
        if self.support_cmd_flag & 0x02 != 0 {
            self.send_cc(0x48, 0x00, 0x00)
                .map_err(|e| format!("IT5711 LampArray disable failed: {e}"))?;
        }
        // Disable beat/audio mode
        self.send_cc(0x31, 0x00, 0x00)
            .map_err(|e| format!("IT5711 Beat disable failed: {e}"))?;

        // Enable built-in hardware effect mode on all ARGB strips (effect_disabled = 0)
        self.send_cc(0x32, 0x00, 0x00)
            .map_err(|e| format!("IT5711 strip builtin effect enable failed: {e}"))?;
        thread::sleep(Duration::from_millis(50));

        // Program all 11 hardware LED zones on IT5711 (0..7 -> 0x20..0x27, 8..10 -> 0x90..0x92)
        let color0: u32 = ((color.r as u32) << 16) | ((color.g as u32) << 8) | (color.b as u32);
        let effect_type = if off {
            GIGABYTE_EFFECT_OFF
        } else {
            GIGABYTE_EFFECT_STATIC
        };
        let eff_brightness = if off { 0 } else { brightness };

        for led in 0u8..11u8 {
            let mut pkt = [0u8; 64];
            pkt[0] = GIGABYTE_REPORT_ID;
            pkt[1] = if led < 8 {
                0x20 + led
            } else {
                0x90 + (led - 8)
            };
            let zone0: u32 = 1u32 << led;
            pkt[2..6].copy_from_slice(&zone0.to_le_bytes());
            pkt[11] = effect_type;
            pkt[12] = eff_brightness;
            pkt[13] = 0; // min_brightness
            pkt[14..18].copy_from_slice(&color0.to_le_bytes());
            self.send_feature(&pkt)
                .map_err(|e| format!("IT5711 zone {led} update failed: {e}"))?;
        }

        // Fast-apply all 11 zones (0x07FF)
        self.send_cc(0x28, 0xFF, 0x07)
            .map_err(|e| format!("IT5711 apply failed: {e}"))?;

        if save_flash && (self.support_cmd_flag & 0x01 != 0) {
            self.send_cc(0x47, 0x01, 0x00)
                .map_err(|e| format!("IT5711 persistent lighting enable failed: {e}"))?;
            thread::sleep(Duration::from_millis(20));
            self.send_cc(0x5E, 0x00, 0x00)
                .map_err(|e| format!("IT5711 flash save failed: {e}"))?;
        }

        Ok(())
    }
}

// ============================================================================
// CLI
// ============================================================================

#[derive(PartialEq, Eq)]
enum Command {
    Apply,
    Check,
    Status,
    Off,
}

struct Options {
    cmd: Command,
    color: Rgb,
    brightness: u8,
    ram: bool,
    mobo: bool,
    save: bool,
    quiet: bool,
}

fn print_usage() {
    eprintln!(
        "\
emeraldrgb — minimal native RGB controller for ENE DDR5 DRAM + Gigabyte IT5711

USAGE:
  emeraldrgb [apply] [HEX] [OPTIONS]   Set static color (default: {def})
  emeraldrgb check [HEX] [OPTIONS]     Verify RAM state; re-apply only if drifted
  emeraldrgb status                    Print live hardware state
  emeraldrgb off [OPTIONS]             Turn RGB off

OPTIONS:
  --ram-only           Only target ENE DDR5 DRAM sticks
  --mobo-only          Only target Gigabyte IT5711 motherboard
  --brightness <0-255> Motherboard brightness (default: 255)
  --save               Also persist state to hardware flash (use sparingly)
  -q, --quiet          Suppress non-error output
  -h, --help           Show this help",
        def = DEFAULT_COLOR.hex()
    );
}

fn parse_args() -> Result<Option<Options>, String> {
    let mut args = env::args().skip(1).peekable();

    let mut cmd = Command::Apply;
    let mut color = DEFAULT_COLOR;
    let mut brightness: u8 = 255;
    let mut ram = true;
    let mut mobo = true;
    let mut save = false;
    let mut quiet = false;
    let mut color_set = false;

    if let Some(first) = args.peek().map(String::as_str) {
        match first {
            "apply" => {
                cmd = Command::Apply;
                args.next();
            }
            "check" => {
                cmd = Command::Check;
                args.next();
            }
            "status" => {
                cmd = Command::Status;
                args.next();
            }
            "off" => {
                cmd = Command::Off;
                args.next();
            }
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            _ => {}
        }
    }

    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                print_usage();
                return Ok(None);
            }
            "--ram-only" => {
                ram = true;
                mobo = false;
            }
            "--mobo-only" => {
                ram = false;
                mobo = true;
            }
            "--save" => save = true,
            "-q" | "--quiet" => quiet = true,
            "--brightness" => {
                let v = args
                    .next()
                    .ok_or_else(|| "--brightness requires a value (0-255)".to_string())?;
                brightness = v
                    .parse::<u8>()
                    .map_err(|_| format!("invalid brightness '{v}' (expected 0-255)"))?;
            }
            s if s.starts_with('-') => {
                return Err(format!("unknown option '{s}'"));
            }
            s => {
                if color_set {
                    return Err(format!("unexpected extra argument '{s}'"));
                }
                color = Rgb::parse_hex(s)?;
                color_set = true;
            }
        }
    }

    Ok(Some(Options {
        cmd,
        color,
        brightness,
        ram,
        mobo,
        save,
        quiet,
    }))
}

fn run(opts: Options) -> Result<(), String> {
    let _lock = acquire_lock().map_err(|e| format!("failed to acquire lock: {e}"))?;

    match opts.cmd {
        Command::Status => {
            match Smbus::open_i801() {
                Ok(bus) => {
                    let sticks = discover_ene_sticks(&bus, true);
                    println!("SMBus: {} ({} ENE stick(s))", bus.path.display(), sticks.len());
                    for st in sticks {
                        let active_colors = if st.direct != 0 {
                            &st.direct_colors
                        } else {
                            &st.effect_colors
                        };
                        let first = active_colors
                            .first()
                            .copied()
                            .unwrap_or(Rgb::OFF)
                            .hex();
                        let uniform = active_colors
                            .first()
                            .map(|f| active_colors.iter().all(|c| c == f))
                            .unwrap_or(true);
                        let color_desc = if uniform {
                            first
                        } else {
                            format!("{first} (mixed)")
                        };
                        println!(
                            "  0x{:02X} {} | leds={} | mode={} (direct={}, reg={}) | color={}",
                            st.addr,
                            st.name,
                            st.led_count,
                            ene_mode_name(st.direct, st.mode),
                            st.direct,
                            st.mode,
                            color_desc
                        );
                    }
                }
                Err(e) => println!("SMBus: error ({e})"),
            }

            match GigabyteIt5711::open() {
                Ok(mb) => {
                    println!(
                        "Motherboard: {} | {} | fw={} | chip=0x{:08X} | flags=0x{:02X}",
                        mb.path.display(),
                        mb.product,
                        mb.fw_version,
                        mb.chip_id,
                        mb.support_cmd_flag
                    );
                }
                Err(e) => println!("Motherboard: error ({e})"),
            }
            Ok(())
        }

        Command::Check => {
            let bus = Smbus::open_i801()?;
            let sticks = discover_ene_sticks(&bus, false);
            if sticks.is_empty() {
                return Err(format!("no ENE DRAM sticks found on {}", bus.path.display()));
            }
            let mut fixed = 0usize;
            for st in &sticks {
                if !stick_matches_static(st, opts.color, false) {
                    apply_ene_stick(&bus, st.addr, st.led_count, opts.color, false, false)?;
                    fixed += 1;
                    if !opts.quiet {
                        println!(
                            "Fixed ENE DRAM 0x{:02X} (was {}) -> Static {}",
                            st.addr,
                            ene_mode_name(st.direct, st.mode),
                            opts.color.hex()
                        );
                    }
                }
            }
            if fixed == 0 && !opts.quiet {
                println!(
                    "OK: {} ENE DRAM stick(s) already Static {}",
                    sticks.len(),
                    opts.color.hex()
                );
            }
            Ok(())
        }

        Command::Apply | Command::Off => {
            let off = opts.cmd == Command::Off;
            let color = if off { Rgb::OFF } else { opts.color };
            let mut errors: Vec<String> = Vec::new();

            if opts.ram {
                match Smbus::open_i801() {
                    Ok(bus) => {
                        let sticks = discover_ene_sticks(&bus, false);
                        if sticks.is_empty() {
                            errors.push(format!(
                                "no ENE DRAM sticks found on {}",
                                bus.path.display()
                            ));
                        }
                        for st in &sticks {
                            match apply_ene_stick(&bus, st.addr, st.led_count, color, off, opts.save)
                            {
                                Ok(()) => {
                                    if !opts.quiet {
                                        let state = if off {
                                            "Off".to_string()
                                        } else {
                                            format!("Static {}", color.hex())
                                        };
                                        let saved = if opts.save { " [saved]" } else { "" };
                                        println!(
                                            "ENE DRAM 0x{:02X}: {state} (verified){saved}",
                                            st.addr
                                        );
                                    }
                                }
                                Err(e) => errors.push(e),
                            }
                        }
                    }
                    Err(e) => errors.push(e),
                }
            }

            if opts.mobo {
                match GigabyteIt5711::open() {
                    Ok(mb) => match mb.apply_static(color, opts.brightness, off, opts.save) {
                        Ok(()) => {
                            if !opts.quiet {
                                let state = if off {
                                    "Off".to_string()
                                } else {
                                    format!("Static {}", color.hex())
                                };
                                let saved = if opts.save { " [saved]" } else { "" };
                                println!("Gigabyte {}: {state}{saved}", mb.product);
                            }
                        }
                        Err(e) => errors.push(e),
                    },
                    Err(e) => errors.push(e),
                }
            }

            if errors.is_empty() {
                Ok(())
            } else {
                Err(errors.join("; "))
            }
        }
    }
}

fn main() -> ExitCode {
    let opts = match parse_args() {
        Ok(Some(o)) => o,
        Ok(None) => return ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("emeraldrgb: {e}");
            return ExitCode::from(2);
        }
    };

    if let Err(e) = run(opts) {
        eprintln!("emeraldrgb: {e}");
        return ExitCode::FAILURE;
    }

    ExitCode::SUCCESS
}
