#!/usr/bin/env bash
set -euo pipefail

DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"

install -Dm755 "$DIR/target/release/emeraldrgb" /usr/local/bin/emeraldrgb
install -Dm644 "$DIR/systemd/emeraldrgb.service" /etc/systemd/system/emeraldrgb.service
install -Dm644 "$DIR/systemd/emeraldrgb-check.service" /etc/systemd/system/emeraldrgb-check.service
install -Dm644 "$DIR/systemd/emeraldrgb-check.timer" /etc/systemd/system/emeraldrgb-check.timer
install -Dm644 "$DIR/systemd/99-emeraldrgb.rules" /etc/udev/rules.d/99-emeraldrgb.rules
install -Dm644 "$DIR/systemd/emeraldrgb-i2c.conf" /etc/modules-load.d/emeraldrgb-i2c.conf

udevadm control --reload-rules
udevadm trigger --subsystem-match=hidraw --subsystem-match=i2c-dev
systemctl daemon-reload
systemctl enable --now emeraldrgb.service emeraldrgb-check.timer

echo "Installed /usr/local/bin/emeraldrgb and enabled boot/wake + drift-check systemd units."
