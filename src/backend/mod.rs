// SPDX-License-Identifier: GPL-3.0-only
// Copyright 2026 Artem Wittermann

pub mod bluez;
pub mod sysfs;

use std::cmp::Ordering;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use cosmic::iced::Subscription;
use cosmic::iced::futures::SinkExt;
use cosmic::iced::futures::channel::mpsc::Sender;
use cosmic::iced::stream;
use rustix::event::{PollFd, PollFlags, poll};
use rustix::io::Errno;

use crate::config::ICON;
use crate::fl;

/// A wireless device that reports a battery.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WirelessDevice {
    /// Stable identifier, unique per device.
    pub id: String,
    /// Human readable name.
    pub name: String,
    pub kind: DeviceKind,
    /// Charge percentage, when the device reports one.
    pub capacity: Option<u8>,
    pub state: ChargeState,
    /// The wireless link is up.
    ///
    /// For device-scoped supplies the kernel reuses `online` to report whether
    /// the peripheral is reachable, not whether external power is present. A
    /// mouse that is switched off or out of range reports `online=0` while
    /// leaving its last known capacity in place.
    pub connected: bool,
    /// The device reported as connected within the recent window.
    ///
    /// A peripheral on a charging cable stops answering for tens of seconds at
    /// a time while it sleeps, which is not the same as being switched off or
    /// out of range. Kept separate from `connected` so the link state itself
    /// stays truthful.
    pub recently_seen: bool,
}

impl WirelessDevice {
    /// Label describing the device's current state.
    ///
    /// A device that is out of range keeps reporting its last known capacity,
    /// so the link state takes precedence over the charge state. BlueZ reports
    /// a level but no charge state, so a reachable Bluetooth device reads as
    /// connected rather than unknown.
    pub fn status_label(&self) -> String {
        if self.connected {
            if self.state == ChargeState::Unknown {
                fl!("state-connected")
            } else {
                self.state.label()
            }
        } else if self.recently_seen {
            // The reading predates the sleep, so say that rather than calling
            // a peripheral that is on a charging cable gone.
            fl!("state-last-seen")
        } else {
            fl!("state-disconnected")
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeviceKind {
    Mouse,
    Keyboard,
    Headset,
    Gamepad,
    Other,
}

impl DeviceKind {
    pub fn from_sysfs(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "mouse" => Self::Mouse,
            "keyboard" => Self::Keyboard,
            "headset" | "headphones" | "audio" => Self::Headset,
            "joystick" | "gamepad" | "gaming-input" => Self::Gamepad,
            _ => Self::Other,
        }
    }

    /// Maps a BlueZ `Device1.Icon` name to a device kind.
    ///
    /// BlueZ reports freedesktop icon names, without the `-symbolic` suffix
    /// the theme appends.
    pub fn from_bluez_icon(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "input-mouse" => Self::Mouse,
            "input-keyboard" => Self::Keyboard,
            "audio-headphones" | "audio-headset" | "audio-card" => Self::Headset,
            "input-gaming" => Self::Gamepad,
            _ => Self::Other,
        }
    }

    pub fn icon_name(self) -> &'static str {
        match self {
            Self::Mouse => "input-mouse-symbolic",
            Self::Keyboard => "input-keyboard-symbolic",
            Self::Headset => "audio-headphones-symbolic",
            Self::Gamepad => "input-gaming-symbolic",
            Self::Other => ICON,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChargeState {
    Charging,
    Discharging,
    Full,
    NotCharging,
    Empty,
    Unknown,
}

impl ChargeState {
    pub fn from_sysfs(value: &str) -> Self {
        match value.trim().to_ascii_lowercase().as_str() {
            "charging" => Self::Charging,
            "discharging" => Self::Discharging,
            "full" => Self::Full,
            "not charging" => Self::NotCharging,
            "empty" => Self::Empty,
            _ => Self::Unknown,
        }
    }

    pub fn label(self) -> String {
        match self {
            Self::Charging => fl!("state-charging"),
            Self::Discharging => fl!("state-discharging"),
            Self::Full => fl!("state-full"),
            Self::NotCharging => fl!("state-not-charging"),
            Self::Empty => fl!("state-empty"),
            Self::Unknown => fl!("state-unknown"),
        }
    }
}

/// A source that could not be read during a scan.
///
/// Without this the panel cannot tell an empty desk from a broken backend:
/// both used to arrive as an empty device list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// `/sys/class/power_supply` could not be read.
    Sysfs,
    /// BlueZ did not answer.
    Bluetooth,
}

/// One scan of both sources.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    pub devices: Vec<WirelessDevice>,
    /// Sources that failed on this scan. When this is not empty, `devices` is
    /// the last good list rather than a fresh one.
    pub faults: Vec<Fault>,
}

#[derive(Debug, Clone)]
pub enum BackendEvent {
    Snapshot(Snapshot),
}

/// How often the power supplies are re-read.
///
/// Polling is the only way to observe this hardware. The `kysona` driver
/// exposes `capacity` and `status` as attributes computed on read: it never
/// calls `power_supply_changed()`, so the kernel emits no uevent, and because
/// nothing is written to sysfs there is no inotify notification either. A
/// scan is a handful of small file reads, so a short interval is cheap.
const POLL_INTERVAL: Duration = Duration::from_secs(1);

/// How long the udev monitor waits for an event before checking whether the
/// applet is still listening.
const MONITOR_TIMEOUT_MS: i32 = 1_000;

/// How often BlueZ is asked for its object tree.
///
/// The sysfs poll has to stay short because the `kysona` driver never signals a
/// change, but that argument does not extend to a full `GetManagedObjects`
/// walk: it marshals every adapter, device and remote GATT object BlueZ knows
/// about, and this process deserializes all of it into a nested map. A battery
/// moves over minutes, so a slower cadence is still responsive while cutting
/// the bus traffic tenfold.
const BLUEZ_INTERVAL: Duration = Duration::from_secs(10);

/// How long a device keeps its place after it stops reporting as connected.
///
/// A peripheral on a charging cable goes quiet for tens of seconds at a time —
/// long enough that a single missed scan used to remove it from the panel — and
/// comes back on its own. Five minutes covers that while still letting a
/// peripheral that was genuinely switched off drop off the list.
const RECENT_WINDOW: Duration = Duration::from_secs(300);

/// How long a single BlueZ call may take before it counts as a failure.
///
/// Without a bound, a `GetManagedObjects` call that bluetoothd accepts but
/// never answers leaves the scan pending forever: no snapshot is published,
/// the connection is never re-checked, and the panel keeps its last
/// percentages until the applet is restarted. Expiry is reported through the
/// usual path, and the next poll reconnects.
const METHOD_TIMEOUT: Duration = Duration::from_secs(2);

/// Reachable devices first, so a peripheral that is switched off does not push
/// the live ones down the list.
fn by_reachability(a: &WirelessDevice, b: &WirelessDevice) -> Ordering {
    b.connected
        .cmp(&a.connected)
        .then_with(|| a.name.cmp(&b.name))
}

/// Combines the two sources into one list.
///
/// A Bluetooth peripheral can appear in both: the kernel exposes a
/// `power_supply` for HID devices it drives, and BlueZ reports the same battery
/// over D-Bus. Each source keeps what it is authoritative for rather than one
/// replacing the other. BlueZ knows the link state and carries the alias, but
/// reports no charge state, so the kernel's `status` is preserved: discarding
/// the whole sysfs row made a peripheral that was plugged in and charging read
/// as "Connected" instead of "Charging".
fn merge(sysfs: Vec<WirelessDevice>, bluez: Vec<WirelessDevice>) -> Vec<WirelessDevice> {
    let mut devices = bluez;

    for device in sysfs {
        match devices.iter_mut().find(|known| same_device(known, &device)) {
            Some(known) => {
                if known.state == ChargeState::Unknown {
                    known.state = device.state;
                }

                if known.capacity.is_none() {
                    known.capacity = device.capacity;
                }
            }
            None => devices.push(device),
        }
    }

    devices.sort_by(by_reachability);
    devices
}

/// The MAC address BlueZ encodes in a device's object path.
///
/// Only a complete address is accepted. A partial one turns the substring
/// match in [`same_device`] into a wildcard, because `contains("")` holds for
/// every string, and a path ending in `dev_` would then match — and hide —
/// every sysfs device on the machine.
fn bluez_address(id: &str) -> Option<String> {
    // sysfs supply names are not object paths, and `merge` compares entries
    // from either source.
    if !id.starts_with('/') {
        return None;
    }

    let address = id.rsplit('/').next()?.strip_prefix("dev_")?;
    let octets: Vec<&str> = address.split('_').collect();

    let complete = octets.len() == 6
        && octets
            .iter()
            .all(|octet| octet.len() == 2 && octet.chars().all(|c| c.is_ascii_hexdigit()));

    if !complete {
        return None;
    }

    Some(address.replace('_', ":").to_ascii_lowercase())
}

/// Whether a BlueZ device and a sysfs device describe the same peripheral.
///
/// The kernel names a Bluetooth HID battery after the device's address, so the
/// address is the only identifier the two sources share. Devices whose supply
/// is named after the driver instead, such as `hidpp_battery_0`, are not
/// matched and show up twice.
fn same_device(bluez: &WirelessDevice, sysfs: &WirelessDevice) -> bool {
    bluez_address(&bluez.id)
        .is_some_and(|address| sysfs.id.to_ascii_lowercase().contains(&address))
}

/// Keeps a system bus connection alive across scans.
///
/// BlueZ is optional: a machine without bluetoothd still gets the sysfs
/// devices, so a failed connection is not an error.
#[derive(Default)]
struct BluezLink {
    connection: Option<zbus::Connection>,
    failing: bool,
    /// Whether BlueZ has ever answered. Only a source that worked and then
    /// stopped is an outage; a desktop without bluetoothd is supported.
    succeeded: bool,
}

impl BluezLink {
    /// Returns the Bluetooth devices, or `None` when the source could not be
    /// read.
    ///
    /// `None` means "unknown", not "no devices". Publishing an empty list
    /// would drop every Bluetooth peripheral from the panel, and because BlueZ
    /// wins the merge against its sysfs twin, a bluetoothd restart would make
    /// each of those devices reappear under a different id.
    async fn scan(&mut self) -> Option<Vec<WirelessDevice>> {
        if self
            .connection
            .as_ref()
            .is_some_and(|connection| connection.is_closed())
        {
            self.connection = None;
        }

        if self.connection.is_none() {
            match zbus::connection::Builder::system()
                .method_timeout(METHOD_TIMEOUT)
                .build()
                .await
            {
                Ok(connection) => self.connection = Some(connection),
                Err(err) => {
                    self.report(&err);
                    return None;
                }
            }
        }

        let Some(connection) = self.connection.as_ref() else {
            return None;
        };

        match bluez::scan(connection).await {
            Ok(devices) => {
                if self.failing {
                    tracing::info!("bluetooth is reachable again");
                    self.failing = false;
                }

                self.succeeded = true;
                Some(devices)
            }
            Err(err) => {
                self.report(&err);
                None
            }
        }
    }

    /// Logs a failure once, rather than on every poll.
    ///
    /// BlueZ is optional, so a machine that never reached it only gets a
    /// debug line. A source that worked and then stopped is a fault the user
    /// should be able to see in the log.
    fn report(&mut self, err: &zbus::Error) {
        if self.failing {
            return;
        }

        if self.succeeded {
            tracing::warn!(?err, "bluetooth stopped answering");
        } else {
            tracing::debug!(?err, "bluetooth unavailable");
        }

        self.failing = true;
    }
}

/// The last good scan of each source, and which sources are unreadable.
///
/// A failed source falls back to its own previous result rather than to the
/// previous merged list, because the two fail independently: BlueZ is
/// optional, and a machine without bluetoothd still has to show its 2.4 GHz
/// peripherals.
#[derive(Debug, Default)]
struct LastGood {
    sysfs: Option<Vec<WirelessDevice>>,
    bluez: Option<Vec<WirelessDevice>>,
    /// Whether BlueZ has answered at least once, which is what separates a
    /// machine without bluetoothd from one whose bluetoothd stopped.
    bluez_seen: bool,
    faults: Vec<Fault>,
    /// When each device was last seen connected.
    recent: HashMap<String, Instant>,
}

impl LastGood {
    /// Records a sysfs scan. `None` means the tree could not be read.
    fn record_sysfs(&mut self, devices: Option<Vec<WirelessDevice>>) {
        match devices {
            Some(devices) => {
                self.sysfs = Some(devices);
                self.faults.retain(|fault| *fault != Fault::Sysfs);
            }
            // sysfs is not optional: if it cannot be read, no peripheral can
            // be found at all.
            None => self.raise(Fault::Sysfs),
        }
    }

    /// Records a BlueZ scan. `None` means the source could not be read.
    fn record_bluez(&mut self, devices: Option<Vec<WirelessDevice>>) {
        match devices {
            Some(devices) => {
                self.bluez = Some(devices);
                self.bluez_seen = true;
                self.faults.retain(|fault| *fault != Fault::Bluetooth);
            }
            // BlueZ is optional, so a source that was never reachable is the
            // documented supported state, not a fault. Only a source that
            // worked and then stopped counts as one.
            None if self.bluez_seen => self.raise(Fault::Bluetooth),
            None => {}
        }
    }

    /// What to publish: both sources merged, with the faults as they stand.
    fn snapshot(&mut self) -> Snapshot {
        let mut devices = merge(
            self.sysfs.clone().unwrap_or_default(),
            self.bluez.clone().unwrap_or_default(),
        );

        mark_recent(&mut devices, &mut self.recent, Instant::now());

        Snapshot {
            devices,
            faults: self.faults.clone(),
        }
    }

    /// Records a fault that was not there yet, so callers can log the
    /// transition rather than every poll.
    fn raise(&mut self, fault: Fault) {
        if !self.faults.contains(&fault) {
            self.faults.push(fault);
        }
    }
}

/// Records which devices are connected now, and marks the ones that were
/// connected recently enough to stay listed.
///
/// `now` is a parameter so the window can be tested without waiting for it.
fn mark_recent(
    devices: &mut [WirelessDevice],
    recent: &mut HashMap<String, Instant>,
    now: Instant,
) {
    for device in devices.iter_mut() {
        if device.connected {
            recent.insert(device.id.clone(), now);
            device.recently_seen = true;
        } else {
            device.recently_seen = recent
                .get(&device.id)
                .is_some_and(|seen| now.saturating_duration_since(*seen) < RECENT_WINDOW);
        }
    }

    recent.retain(|_, seen| now.saturating_duration_since(*seen) < RECENT_WINDOW);
}

/// Reads whichever sources are due, and returns what to publish.
async fn scan_once(bluez: &mut BluezLink, last: &mut LastGood, scan_bluez: bool) -> Snapshot {
    // The `kysona` driver computes `capacity` and `status` on read, so this
    // can block on a HID transaction. The applet runs on libcosmic's
    // single-worker runtime, where blocking here would stall every other task,
    // including the zbus work this same scan is about to wait on.
    let sysfs = match tokio::task::spawn_blocking(sysfs::scan).await {
        Ok(Ok(devices)) => Some(devices),
        Ok(Err(err)) => {
            // Only on the transition, so a permanently unreadable tree does
            // not write a warning every second.
            if !last.faults.contains(&Fault::Sysfs) {
                tracing::warn!(?err, "failed to read the power supplies");
            }

            None
        }
        Err(err) => {
            tracing::warn!(?err, "the power supply scan did not finish");

            None
        }
    };

    last.record_sysfs(sysfs);

    // Skipped rather than failed: a source that is not due keeps both its last
    // result and its fault state.
    if scan_bluez {
        last.record_bluez(bluez.scan().await);
    }

    last.snapshot()
}

/// Emits a snapshot on start and again whenever the devices change.
pub fn subscription() -> Subscription<BackendEvent> {
    Subscription::run_with("wireless-backend", |_| {
        stream::channel(16, |mut output: Sender<BackendEvent>| async move {
            let mut bluez = BluezLink::default();
            let mut last_good = LastGood::default();

            let mut current = scan_once(&mut bluez, &mut last_good, true).await;

            if output
                .send(BackendEvent::Snapshot(current.clone()))
                .await
                .is_err()
            {
                tracing::debug!("the applet stopped listening, ending the backend");
                return;
            }

            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<()>();

            // The monitor is built inside the thread because udev::MonitorSocket
            // is not Send. Only the channel sender crosses the boundary.
            std::thread::spawn(move || {
                let socket = match udev::MonitorBuilder::new()
                    .and_then(|builder| builder.match_subsystem("power_supply"))
                    .and_then(|builder| builder.listen())
                {
                    Ok(socket) => socket,
                    Err(err) => {
                        tracing::warn!(?err, "failed to start udev monitor");
                        return;
                    }
                };

                tracing::debug!("udev monitor listening on power_supply");

                loop {
                    // Bounded rather than infinite so the thread can notice
                    // that its receiver is gone: an applet removed from the
                    // panel should not leave a thread parked on a monitor
                    // socket for the rest of the session.
                    if tx.is_closed() {
                        break;
                    }

                    let mut fds = [PollFd::new(&socket, PollFlags::IN)];

                    match poll(&mut fds, MONITOR_TIMEOUT_MS) {
                        // Nothing arrived, so re-check the receiver first.
                        Ok(0) => continue,
                        Ok(_) => {}
                        Err(Errno::INTR) => continue,
                        Err(err) => {
                            tracing::warn!(?err, "udev poll failed");
                            break;
                        }
                    }

                    // A level-triggered error keeps `poll` returning
                    // immediately while the socket yields no events, which
                    // spins a core with nothing to log. Check the flags
                    // instead of reading every wakeup as data.
                    if fds[0]
                        .revents()
                        .intersects(PollFlags::ERR | PollFlags::HUP | PollFlags::NVAL)
                    {
                        tracing::warn!("udev monitor failed, polling only");
                        break;
                    }

                    // The monitor socket is non-blocking, so every queued event
                    // has to be drained before waiting again.
                    let mut received = false;
                    for _event in socket.iter() {
                        received = true;
                    }

                    if received && tx.send(()).is_err() {
                        break;
                    }
                }

                tracing::debug!("udev monitor stopped");
            });

            // The monitor still earns its keep for genuine hotplug, such as the
            // receiver being plugged in or pulled out.
            let mut interval = tokio::time::interval(POLL_INTERVAL);
            // A scan that overruns the interval must delay the next one rather
            // than queue it: the default `Burst` repays every missed tick with
            // a back-to-back rescan, exactly when the machine is already busy.
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval.tick().await;

            let mut bluez_interval = tokio::time::interval(BLUEZ_INTERVAL);
            bluez_interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            bluez_interval.tick().await;

            loop {
                let mut scan_bluez = false;

                tokio::select! {
                    Some(()) = rx.recv() => {
                        tracing::debug!("power supply changed, rescanning");
                        scan_bluez = true;
                    }
                    _ = interval.tick() => {}
                    _ = bluez_interval.tick() => scan_bluez = true
                }

                let snapshot = scan_once(&mut bluez, &mut last_good, scan_bluez).await;
                if snapshot == current {
                    continue;
                }

                current = snapshot.clone();

                // A closed channel is the only signal that the UI is gone;
                // discarding it leaves the loop scanning forever.
                if output
                    .send(BackendEvent::Snapshot(snapshot))
                    .await
                    .is_err()
                {
                    tracing::debug!("the applet stopped listening, ending the backend");
                    return;
                }
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, connected: bool) -> WirelessDevice {
        WirelessDevice {
            id: id.to_owned(),
            name: name.to_owned(),
            kind: DeviceKind::Other,
            capacity: Some(50),
            state: ChargeState::Unknown,
            connected,
            recently_seen: false,
        }
    }

    #[test]
    fn extracts_the_address_from_a_bluez_path() {
        assert_eq!(
            bluez_address("/org/bluez/hci0/dev_68_CA_C4_D3_21_90").as_deref(),
            Some("68:ca:c4:d3:21:90")
        );
    }

    #[test]
    fn adapter_paths_have_no_address() {
        assert_eq!(bluez_address("/org/bluez/hci0"), None);
        assert_eq!(bluez_address("/org/bluez"), None);
    }

    #[test]
    fn incomplete_addresses_are_not_addresses() {
        assert_eq!(bluez_address("/org/bluez/hci0/dev_"), None);
        assert_eq!(bluez_address("/org/bluez/hci0/dev_68_CA"), None);
        assert_eq!(bluez_address("/org/bluez/hci0/dev_68_CA_C4_D3_21_9G"), None);
        // Not an object path, so it is a sysfs name rather than a BlueZ one.
        assert_eq!(bluez_address("dev_68_CA_C4_D3_21_90"), None);
    }

    #[test]
    fn a_malformed_path_hides_no_devices() {
        // Regression: a path ending in `dev_` decoded to an empty address, and
        // `contains("")` matches every string, so merge dropped every sysfs
        // device and the panel showed nothing but Bluetooth entries.
        let malformed = device("/org/bluez/hci0/dev_", "Broken", true);
        let sysfs = device("kysona-0003:3554:F58A.0005-battery", "Compx VXE", true);

        assert!(!same_device(&malformed, &sysfs));
        assert_eq!(merge(vec![sysfs], vec![malformed]).len(), 2);
    }

    #[test]
    fn matches_a_bluetooth_device_to_its_sysfs_supply() {
        let bluez = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        let sysfs = device("hid-68:ca:c4:d3:21:90-battery", "AirPods Pro", true);

        assert!(same_device(&bluez, &sysfs));
    }

    #[test]
    fn does_not_match_unrelated_devices() {
        let bluez = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        let sysfs = device("kysona-0003:3554:F58A.0005-battery", "Compx VXE", true);

        assert!(!same_device(&bluez, &sysfs));
    }

    #[test]
    fn bluez_wins_over_a_duplicate_sysfs_entry() {
        let bluez = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        let sysfs = device("hid-68:ca:c4:d3:21:90-battery", "AirPods Pro", false);

        let merged = merge(vec![sysfs], vec![bluez]);

        assert_eq!(merged.len(), 1);
        assert!(merged[0].connected);
        assert_eq!(merged[0].id, "/org/bluez/hci0/dev_68_CA_C4_D3_21_90");
    }

    #[test]
    fn a_duplicate_keeps_the_sysfs_charge_state() {
        // BlueZ reports a level but no charge state, so the merged entry has
        // to take the kernel's `status` and any capacity BlueZ lacks, or a
        // peripheral that is plugged in and charging reads as merely
        // connected.
        let mut bluez = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        bluez.capacity = None;
        let mut sysfs = device("hid-68:ca:c4:d3:21:90-battery", "AirPods Pro", true);
        sysfs.state = ChargeState::Charging;
        sysfs.capacity = Some(85);

        let merged = merge(vec![sysfs], vec![bluez]);

        assert_eq!(merged.len(), 1);
        assert_eq!(merged[0].state, ChargeState::Charging);
        assert_eq!(merged[0].capacity, Some(85));
        assert!(merged[0].connected);
    }

    #[test]
    fn keeps_devices_from_both_sources() {
        let bluez = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        let sysfs = device("kysona-0003:3554:F58A.0005-battery", "Compx VXE", true);

        let merged = merge(vec![sysfs], vec![bluez]);

        assert_eq!(merged.len(), 2);
    }

    #[test]
    fn reachable_devices_sort_first() {
        let offline = device("a", "Zeta", false);
        let online = device("b", "Alpha", true);

        let merged = merge(vec![offline], vec![online]);

        assert_eq!(merged[0].name, "Alpha");
        assert_eq!(merged[1].name, "Zeta");
    }

    #[test]
    fn a_missing_bluetooth_service_is_not_a_fault() {
        // BlueZ is optional, so a machine that has never reached it must still
        // show its sysfs peripherals and must not claim anything is broken.
        let mut last = LastGood::default();

        last.record_sysfs(Some(vec![device("a", "Compx VXE", true)]));
        last.record_bluez(None);

        let snapshot = last.snapshot();

        assert_eq!(snapshot.devices.len(), 1);
        assert!(snapshot.faults.is_empty());
    }

    #[test]
    fn a_source_that_is_not_due_keeps_its_fault() {
        let mut last = LastGood::default();
        let airpods = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        last.record_bluez(Some(vec![airpods]));
        last.record_bluez(None);

        // The next sysfs tick does not ask BlueZ again, so the outage has to
        // survive it rather than clear itself between BlueZ polls.
        last.record_sysfs(Some(Vec::new()));

        assert_eq!(last.snapshot().faults, vec![Fault::Bluetooth]);
    }

    #[test]
    fn a_failed_sysfs_keeps_the_bluetooth_devices() {
        let mut last = LastGood::default();
        let airpods = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        last.record_sysfs(Some(vec![device("a", "Compx VXE", true)]));
        last.record_bluez(Some(vec![airpods.clone()]));

        last.record_sysfs(None);
        last.record_bluez(Some(vec![airpods]));

        let snapshot = last.snapshot();

        assert_eq!(snapshot.faults, vec![Fault::Sysfs]);
        assert_eq!(snapshot.devices.len(), 2);
    }

    #[test]
    fn a_bluetooth_outage_keeps_its_last_devices() {
        let mut last = LastGood::default();
        let airpods = device("/org/bluez/hci0/dev_68_CA_C4_D3_21_90", "AirPods Pro", true);
        last.record_sysfs(Some(Vec::new()));
        last.record_bluez(Some(vec![airpods.clone()]));

        last.record_bluez(None);

        let snapshot = last.snapshot();

        assert_eq!(snapshot.faults, vec![Fault::Bluetooth]);
        // The device was reachable, so the snapshot carries it and records the
        // sighting that keeps it listed through the next outage.
        assert_eq!(
            snapshot.devices,
            vec![WirelessDevice {
                recently_seen: true,
                ..airpods
            }]
        );
    }

    #[test]
    fn a_clean_scan_clears_the_faults() {
        let mut last = LastGood::default();
        last.record_sysfs(None);

        last.record_sysfs(Some(Vec::new()));
        last.record_bluez(Some(Vec::new()));

        let snapshot = last.snapshot();

        assert!(snapshot.faults.is_empty());
    }

    /// Exercises the whole scan path against the live system, including the
    /// blocking-pool hop for sysfs. Run with
    /// `cargo test -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn scans_both_sources() {
        let mut bluez = BluezLink::default();
        let mut last = LastGood::default();

        let snapshot = scan_once(&mut bluez, &mut last, true).await;

        println!("{snapshot:#?}");
    }

    #[test]
    fn connected_device_without_a_charge_state_reads_as_connected() {
        let mut device = device("a", "AirPods Pro", true);
        device.state = ChargeState::Unknown;

        assert_eq!(device.status_label(), "Connected");
    }

    #[test]
    fn connected_device_with_a_charge_state_reports_it() {
        let mut device = device("a", "Compx VXE", true);
        device.state = ChargeState::Discharging;

        assert_eq!(device.status_label(), "Discharging");
    }

    #[test]
    fn disconnected_device_ignores_its_charge_state() {
        let mut device = device("a", "Compx VXE", false);
        device.state = ChargeState::Charging;

        assert_eq!(device.status_label(), "Disconnected");
    }

    #[test]
    fn maps_bluez_icons() {
        assert_eq!(DeviceKind::from_bluez_icon("input-mouse"), DeviceKind::Mouse);
        assert_eq!(
            DeviceKind::from_bluez_icon("input-keyboard"),
            DeviceKind::Keyboard
        );
        assert_eq!(
            DeviceKind::from_bluez_icon("audio-headphones"),
            DeviceKind::Headset
        );
        assert_eq!(
            DeviceKind::from_bluez_icon("input-gaming"),
            DeviceKind::Gamepad
        );
        assert_eq!(DeviceKind::from_bluez_icon("phone"), DeviceKind::Other);
        assert_eq!(DeviceKind::from_bluez_icon(""), DeviceKind::Other);
    }

    #[test]
    fn a_device_on_its_cable_stays_listed_inside_the_window() {
        // Measured: the `kysona` dongle reports `online=0` for minutes at a
        // time while the mouse charges, so the link coming down is not the
        // device leaving.
        let mut devices = vec![device("a", "Compx VXE", true)];
        let mut recent = HashMap::new();
        let now = Instant::now();

        mark_recent(&mut devices, &mut recent, now);
        assert!(devices[0].recently_seen);

        devices[0].connected = false;
        mark_recent(&mut devices, &mut recent, now + Duration::from_secs(60));

        assert!(devices[0].recently_seen);
        assert_eq!(devices[0].status_label(), "Last seen");
    }

    #[test]
    fn a_device_gone_for_longer_than_the_window_loses_its_entry() {
        let mut devices = vec![device("a", "Compx VXE", true)];
        let mut recent = HashMap::new();
        let now = Instant::now();

        mark_recent(&mut devices, &mut recent, now);

        devices[0].connected = false;
        let later = now + RECENT_WINDOW + Duration::from_secs(1);
        mark_recent(&mut devices, &mut recent, later);

        assert!(!devices[0].recently_seen);
        assert_eq!(devices[0].status_label(), "Disconnected");
        // The sighting goes with it, so a device that comes back later starts a
        // fresh window instead of inheriting one.
        assert!(recent.is_empty());
    }

    #[test]
    fn a_device_that_never_connected_was_not_recently_seen() {
        let mut devices = vec![device("a", "Compx VXE", false)];
        let mut recent = HashMap::new();

        mark_recent(&mut devices, &mut recent, Instant::now());

        assert!(!devices[0].recently_seen);
    }
}
