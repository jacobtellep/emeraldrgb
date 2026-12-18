# emeraldrgb

A tiny, zero-dependency Rust CLI (~350 KB binary) that replaces OpenRGB for setting and maintaining a static RGB color on:

- **ENE DDR5 DRAM** (`AUDA0-E6K5-0101` over Intel `SMBus I801`)
- **Gigabyte `IT5711`** motherboard RGB/ARGB controller (`048D:5711`, HID usage page `0xFF89`, report `0xCC`)

Talks directly to Linux `I2C_SMBUS` and `HIDIOCSFEATURE` ioctls with zero external crates, zero GUI, and no background daemon.

## Why

OpenRGB leaves ENE DDR5 sticks in `Direct` mode while keeping `Rainbow` in the hardware effect register, so a single bus hiccup or sleep/wake cycle causes a stick to revert to rainbow. `emeraldrgb` puts both RAM sticks and all 11 Gigabyte IT5711 zones into hardware **Static** mode, verifies every RAM register via read-back with retries on SMBus contention, and uses an exclusive `flock` so concurrent runs never collide on the bus.

## Hardware safety note

This tool targets the specific hardware above and verifies the `AUDA0-E6K5-0101` device string and `048D:5711` HID report descriptor before writing. Do not modify SMBus addresses blindly—writing to SPD EEPROM addresses (`0x50`–`0x57`) can corrupt DIMM SPD data.

## Build & install

```bash
cargo build --release
sudo ./install.sh
```

`install.sh` installs:
- `/usr/local/bin/emeraldrgb`
- `emeraldrgb.service` — runs `emeraldrgb apply` on boot and after wake from suspend/hibernate
- `emeraldrgb-check.timer` + `emeraldrgb-check.service` — runs `emeraldrgb check` every 2 minutes (read-only unless a stick drifted)
- `/etc/udev/rules.d/99-emeraldrgb.rules` — grants the active local user access without `sudo`
- `/etc/modules-load.d/emeraldrgb-i2c.conf` — ensures `i2c-dev` loads at boot

## Usage

```bash
emeraldrgb              # Apply default #0A4C0A to RAM + motherboard
emeraldrgb 10B981       # Apply a custom hex color
emeraldrgb check        # Verify RAM state; only write if a stick drifted
emeraldrgb status       # Print live hardware state
emeraldrgb off          # Turn RGB off
emeraldrgb --save       # Also persist to hardware flash (use sparingly)
```
