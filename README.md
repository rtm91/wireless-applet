# Wireless

A COSMIC panel applet showing the battery level and charging state of
wireless peripherals: mice, keyboards, headsets and gamepads.

Every reachable device gets its own icon and percentage in the panel, so two
connected peripherals read as two entries rather than one merged number. A
device that reports charging adds a filling battery glyph. The popup lists each
device with its charge state, dims the ones that are switched off or out of
range, and holds the settings.

## Requirements

- COSMIC desktop
- Linux with `/sys/class/power_supply`
- BlueZ, for Bluetooth peripherals (optional — the applet runs without it)
- A Rust toolchain with edition 2024 support, to build

## Build

```sh
cargo build --release
just run            # runs the applet outside the panel
```

## Install

```sh
just install-user               # into ~/.local, no root needed
just build && sudo just install # into /usr, needs root
```

Both install the binary, the desktop entry, the symbolic icon and the
metainfo. `just uninstall-user` and `just uninstall` remove them again.

`just install` only copies the artifacts: it never runs cargo, so the build
happens as you and root only ever writes the finished files.

`just validate` checks the desktop entry and the metainfo against their specs.

## Configuration

The settings sit in the popup, below the divider:

| Setting | Default | Meaning |
|---|---|---|
| Show percentage in panel | on | Show each device's charge next to its icon |
| Hide disconnected devices | off | Drop out-of-range peripherals instead of dimming them |
| Low battery warning | 20% | Charge at or below which the percentage is called out, 5–50% |

They are stored through cosmic-config at
`~/.config/cosmic/io.github.rtm91.WirelessApplet/v1/`, one RON file per key.

## How it works

Two sources are merged into one list:

- **sysfs** — every `/sys/class/power_supply` entry that looks like a
  peripheral: `scope=Device`, or a `wireless` attribute, or a model name that
  names a receiver. This covers 2.4 GHz receivers, which the kernel exposes as
  a power supply named after the driver. For device-scoped supplies `online`
  reports whether the peripheral is reachable rather than whether external
  power is present — but drivers disagree about it: the `kysona` dongle and
  Logitech receivers both report `online=0` while the device sits on its
  charging cable, with `status` still live. A charge state the driver actually
  determined therefore keeps the device listed; `online` only decides the case
  where the driver reports nothing.
- **BlueZ** — `org.bluez.Battery1` on every device in `GetManagedObjects`.

A Bluetooth HID peripheral can appear in both. The kernel names its supply
after the device's address, so the address is the identifier the two sources
share. Each source keeps what only it knows: BlueZ decides the link state and
the name, while the kernel supplies the charge state, which BlueZ does not
report.

sysfs is polled once a second. Polling is the only option for the `kysona`
driver: it computes `capacity` and `status` on read and never calls
`power_supply_changed()`, so no uevent and no inotify notification ever fires.
A udev monitor still runs alongside the poll to catch genuine hotplug, such as
the receiver being plugged in or pulled out.

BlueZ is asked every ten seconds instead. That argument does not extend to it:
`GetManagedObjects` walks every adapter, device and remote GATT object, while a
charge level moves over minutes rather than seconds.

A device that stops being reachable keeps its entry for five minutes past the
last sighting, dimmed and labelled "Last seen". The window exists because of
those drivers: a mouse on its charging cable loses the link for minutes at a
time, and dropping it took the percentage away exactly when somebody was
watching it.

## Known limitations

- Peripherals that only expose battery through a vendor protocol do not
  appear. BlueZ publishes `Battery1` only for devices that expose the standard
  GATT battery service.
- A Bluetooth device drops out of the list as soon as BlueZ withdraws
  `Battery1`, which it does while the device is idle. A sysfs peripheral
  instead keeps its entry for five minutes past its last sighting and is
  labelled "Last seen" until the window closes.
- A peripheral whose driver removes its supply when the device sleeps has
  nothing left to remember, so it goes at once rather than after the window.
- A peripheral that reports only a coarse `capacity_level` shows the level as a
  percentage. `Unknown` is shown as "Not reported" rather than guessed at.
- The charging glyph needs a driver that reports `status`. The `kysona` dongle
  answers `Unknown` for long stretches and `Charging` only while the cable is
  plugged in, so the mark comes and goes with the firmware rather than with
  the link.
- The percentage is whatever the device publishes. The `kysona` dongle on the
  development machine held 95% for ten minutes while its `voltage_now` moved,
  so it is the firmware that decides when the number changes, not the applet.
- A device that stays unreachable for longer than the five-minute window drops
  off the list even if it is charging.
- The low battery warning is a label and a colour in the panel and the popup.
  It is not a notification, so it cannot interrupt when you are looking
  elsewhere.
- Logitech peripherals whose supply is named after the driver
  (`hidpp_battery_0`) do not match their BlueZ entry and show up twice. A
  visible duplicate was chosen over a silent wrong merge.
- UPower is not used. It reads the same sysfs tree, polls at 30 seconds, and
  enumerates no devices at all on the machine this was developed on.

## License

GPL-3.0-only. See [LICENSE](LICENSE).
