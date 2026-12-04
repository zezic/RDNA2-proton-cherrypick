//! `gameinput.dll`: input devices from the host. Gamepads come from XInput
//! (host slots 0-3), with PS5 HID input when XInput reports no pads or both
//! sources are explicitly requested. With no pad the keyboard and the mouse
//! drive one stand-in gamepad ([`binds`], the player's own keys in
//! `keys.txt`). The keyboard is a device of its own too. A poll thread turns
//! host state into readings (a new one per change) and runs device callbacks
//! on connect and disconnect.
#![allow(non_snake_case)]
// Title code calls these through the objects, passing pointers the real API
// would trust.
#![allow(clippy::not_unsafe_ptr_arg_deref)]

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ops::Deref;
use std::ptr::NonNull;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Condvar, LazyLock, Mutex, MutexGuard, PoisonError};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use super::xasync::{E_INVALIDARG, E_NOTIMPL};
use super::xgameruntime::{HRESULT, S_OK};
use crate::{HleExport, HleModule};

#[cfg(any(windows, test))]
#[allow(dead_code, unused_imports)] // parts of it only tests use
mod dualsense;

pub mod binds;
#[cfg(windows)]
pub mod menu;
pub(crate) mod mouse;
use binds::Part;
use mouse::{MapCursor, MenuStepper, Mouse, Pace, WheelStick};

/// The documented errors.
pub const DEVICE_DISCONNECTED: HRESULT = 0x838A_0001_u32 as i32;
pub const DEVICE_NOT_FOUND: HRESULT = 0x838A_0002_u32 as i32;
pub const READING_NOT_FOUND: HRESULT = 0x838A_0003_u32 as i32;
pub const REFERENCE_TOO_OLD: HRESULT = 0x838A_0004_u32 as i32;
const E_NOINTERFACE: HRESULT = 0x8000_4002_u32 as i32;

/// Input kinds (bits) our devices have.
const KEYBOARD_KIND: u32 = 0x10;
const GAMEPAD_KIND: u32 = 0x4_0000;
/// Device status of a connected device: connected, input enabled.
const STATUS_CONNECTED: u32 = 0x3;
const ASYNC_ENUMERATION: u32 = 1;

/// Gamepad buttons; the title maps each bit to one of its pad buttons.
const MENU: u32 = 0x1;
const VIEW: u32 = 0x2;
const A: u32 = 0x4;
const B: u32 = 0x8;
const X: u32 = 0x10;
const Y: u32 = 0x20;
const UP: u32 = 0x40;
const DOWN: u32 = 0x80;
const LEFT: u32 = 0x100;
const RIGHT: u32 = 0x200;
const LEFT_SHOULDER: u32 = 0x400;
const RIGHT_SHOULDER: u32 = 0x800;
const LEFT_STICK: u32 = 0x1000;
const RIGHT_STICK: u32 = 0x2000;

/// Devices: host pad slots, the keyboard's stand-in pad, the keyboard.
const PADS: usize = 4;
const FALLBACK: usize = PADS;
const KEYBOARD: usize = PADS + 1;
const DEVICES: usize = PADS + 2;

/// Readings kept per device for next/previous lookups.
const HISTORY: usize = 256;
const POLL: Duration = Duration::from_millis(8);

const TAB: u8 = 0x09;

/// A gamepad reading: triggers 0 to 1, sticks -1 to 1 (up positive).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct PadState {
    buttons: u32,
    left_trigger: f32,
    right_trigger: f32,
    left_x: f32,
    left_y: f32,
    right_x: f32,
    right_y: f32,
}

/// One key held down: scan code (0xE0xx when extended), character, key.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct KeyState {
    scan_code: u32,
    code_point: u32,
    virtual_key: u8,
    dead_key: bool,
}

const _: () = assert!(size_of::<KeyState>() == 12 && size_of::<PadState>() == 28);

/// Host input, or a fake in tests.
trait Source: Send {
    /// The pad in host slot `slot`, `None` when the slot is empty.
    fn pad(&mut self, slot: usize) -> Option<PadState>;
    /// Keys held down: the keyboard's only while the title's window has
    /// focus, scripted ones (`VICTORY_KEYS_FILE`, `VICTORY_KEYS`) always.
    fn keys(&mut self) -> Vec<KeyState>;
    /// Research (native keyboard): keys for the title's keyboard device only, never the
    /// stand-in pad (`VICTORY_NATIVE_KEYS_FILE`): what the title does with them is its own.
    fn native_keys(&mut self) -> Vec<KeyState> {
        Vec::new()
    }
    /// The mouse's share of the stand-in pad; `wanted` while no pad is
    /// connected. The title looks at the pad about every `window`.
    fn mouse(&mut self, _now: u64, _wanted: bool, _window: Duration) -> Mouse {
        Mouse::default()
    }
    /// Motor speeds: low frequency (left), high frequency (right).
    fn rumble(&mut self, slot: usize, low: u16, high: u16);
}

/// How many current readings the title has taken: what a [`Latch`] counts
/// its looks by.
static LOOKS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A press is reported until the title has taken this many current readings
/// since it began: one would let the poll between a pad reading and a
/// keyboard reading of the same frame drop it.
const LATCH_LOOKS: u64 = 2;
/// ... or this long, for a title that is not reading at all.
const LATCH_MAX: Duration = Duration::from_secs(2);

/// Presses kept until the title has looked.
///
/// The host is polled every [`POLL`] and the title takes the current reading
/// once a frame. At a few frames a second a tap falls between two frames:
/// the key or button is down and up again before the title looks, and the
/// press is lost (seen in the world at about 350 ms a frame: three 60 ms
/// taps of the menu key did nothing, a 1.5 s hold opened the menu). A press
/// is therefore reported from when it begins until the title has looked
/// [`LATCH_LOOKS`] times, even if it was released meanwhile.
#[derive(Default)]
struct Latch {
    /// (key or button, looks when the press began, when it began)
    held: Vec<(u32, u64, Instant)>,
}

impl Latch {
    /// What to report as down: `down` now, plus presses the title has not
    /// seen yet. `looks` is [`LOOKS`] now.
    fn report(&mut self, down: &[u32], looks: u64, now: Instant) -> Vec<u32> {
        self.held.retain(|&(id, at, since)| {
            down.contains(&id) || (looks < at + LATCH_LOOKS && now.duration_since(since) < LATCH_MAX)
        });
        for &id in down {
            if !self.held.iter().any(|h| h.0 == id) {
                self.held.push((id, looks, now));
            }
        }
        self.held.iter().map(|h| h.0).collect()
    }
}

fn fallback(keys: &[KeyState], mouse: &Mouse, layout: &[(u8, binds::Part)]) -> PadState {
    let mut pad = PadState::default();
    for &(_, part) in layout.iter().filter(|b| pressed(keys, mouse, b.0)) {
        match part {
            Part::Button(bit) => pad.buttons |= bit,
            Part::LeftTrigger => pad.left_trigger = 1.0,
            Part::RightTrigger => pad.right_trigger = 1.0,
            Part::Move(x, y) => {
                pad.left_x += x;
                pad.left_y += y;
            }
            Part::Look(x, y) => {
                pad.right_x += x;
                pad.right_y += y;
            }
        }
    }
    pad.left_x = pad.left_x.clamp(-1.0, 1.0);
    pad.left_y = pad.left_y.clamp(-1.0, 1.0);
    pad.right_x = (pad.right_x + mouse.stick.0).clamp(-1.0, 1.0);
    pad.right_y = (pad.right_y + mouse.stick.1).clamp(-1.0, 1.0);
    pad
}

/// Whether a key, or a button of the mouse, is down.
fn pressed(keys: &[KeyState], mouse: &Mouse, vk: u8) -> bool {
    let key = |vk: u8| keys.iter().any(|k| k.virtual_key == vk);
    // Alt+Tab is the system's.
    mouse.buttons.contains(&vk) || (key(vk) && !(vk == TAB && key(mouse::RELEASE)))
}

/// Presses on the stand-in pad the title has not looked at yet stay: at a
/// few frames per second a tap falls between two looks.
#[derive(Default)]
struct Unseen {
    buttons: u32,
    triggers: (f32, f32),
    since: u64,
}

impl Unseen {
    /// No longer than this: the title may not be looking at all.
    const LONGEST: u64 = 600_000;

    /// `pad` with the presses not looked at.
    fn add(&mut self, pad: PadState, now: u64) -> PadState {
        if now >= self.since + Self::LONGEST {
            self.looked(now);
        }
        self.buttons |= pad.buttons;
        self.triggers.0 = self.triggers.0.max(pad.left_trigger);
        self.triggers.1 = self.triggers.1.max(pad.right_trigger);
        PadState {
            buttons: self.buttons,
            left_trigger: self.triggers.0,
            right_trigger: self.triggers.1,
            ..pad
        }
    }

    fn looked(&mut self, now: u64) {
        *self = Unseen {
            since: now,
            ..Default::default()
        };
    }
}

/// Two pads as one: buttons of both, and of each axis and trigger the one
/// pushed further.
fn merged(a: PadState, b: PadState) -> PadState {
    let further = |x: f32, y: f32| if y.abs() > x.abs() { y } else { x };
    PadState {
        buttons: a.buttons | b.buttons,
        left_trigger: further(a.left_trigger, b.left_trigger),
        right_trigger: further(a.right_trigger, b.right_trigger),
        left_x: further(a.left_x, b.left_x),
        left_y: further(a.left_y, b.left_y),
        right_x: further(a.right_x, b.right_x),
        right_y: further(a.right_y, b.right_y),
    }
}

/// Whether the title sees one pad that is always there, fed by the keyboard
/// and by every host pad (on by default; `VICTORY_ONE_PAD=0` shows each host
/// pad as a device of its own, and the stand-in only while there is none).
/// The title keeps to the pad it started with: with the stand-in taken away
/// when a pad was switched on, it showed its controller-disconnected screen
/// until the pad was off again. It also keeps a pad the host lists twice (its
/// own slot and a remapper's) from being two players.
fn one_pad() -> bool {
    std::env::var_os("VICTORY_ONE_PAD").is_none_or(|v| v != "0")
}

#[repr(C)]
struct Table<const N: usize>([*const (); N]);
// SAFETY: function addresses only.
unsafe impl<const N: usize> Sync for Table<N> {}

/// The input object; one per hub.
#[repr(C)]
pub struct Object {
    vtable: &'static Table<22>,
    hub: *const Hub,
}

#[repr(C)]
pub struct Device {
    vtable: &'static Table<21>,
    hub: *const Hub,
    index: usize,
    info: DeviceInfo,
}

/// What a device says about itself. The title reads `id` (+0x20); the rest
/// follows the public layout and is zero where we have nothing to say.
#[repr(C)]
#[derive(Default)]
#[allow(dead_code)] // read by title code
struct DeviceInfo {
    size: u32,
    vendor: u16,
    product: u16,
    revision: u16,
    interface: u8,
    collection: u8,
    usage: [u16; 2],
    versions: [u16; 8],
    id: [u8; 32],
    root_id: [u8; 32],
    family: i32,
    capabilities: u32,
    supported_input: u32,
    rumble_motors: u32,
    /// Counts and optional detail pointers.
    rest: [u64; 26],
}

const _: () = assert!(std::mem::offset_of!(DeviceInfo, id) == 0x20);

fn kind(index: usize) -> u32 {
    if index == KEYBOARD {
        KEYBOARD_KIND
    } else {
        GAMEPAD_KIND
    }
}

impl Device {
    fn new(index: usize) -> Device {
        let mut id = [0; 32];
        id[..7].copy_from_slice(b"victory");
        id[31] = index as u8 + 1;
        let info = DeviceInfo {
            size: size_of::<DeviceInfo>() as u32,
            id,
            root_id: id,
            supported_input: kind(index),
            // Low and high frequency.
            rumble_motors: if index <= FALLBACK { 0x3 } else { 0 },
            ..Default::default()
        };
        Device {
            vtable: &DEVICE,
            hub: std::ptr::null(),
            index,
            info,
        }
    }

    fn hub(&self) -> &'static Hub {
        // SAFETY: set by `Hub::new`; hubs are never freed.
        unsafe { &*self.hub }
    }
}

#[derive(PartialEq)]
enum Value {
    Pad(PadState),
    Keys(Vec<KeyState>),
}

#[repr(C)]
pub struct Reading {
    vtable: &'static Table<25>,
    refs: AtomicU32,
    device: *const Device,
    sequence: u64,
    timestamp: u64,
    value: Value,
}

impl Reading {
    fn kind(&self) -> u32 {
        match self.value {
            Value::Pad(_) => GAMEPAD_KIND,
            Value::Keys(_) => KEYBOARD_KIND,
        }
    }
}

/// A counted reference to a reading.
struct Ref(NonNull<Reading>);

impl Ref {
    fn new(reading: Reading) -> Ref {
        Ref(NonNull::from(Box::leak(Box::new(reading))))
    }

    /// Another reference, for the title.
    fn share(&self) -> *const Reading {
        reading_add_ref(self.0.as_ptr());
        self.0.as_ptr()
    }
}

impl Deref for Ref {
    type Target = Reading;
    fn deref(&self) -> &Reading {
        // SAFETY: we hold a reference, so it is alive.
        unsafe { self.0.as_ref() }
    }
}

impl Drop for Ref {
    fn drop(&mut self) {
        reading_release(self.0.as_ptr());
    }
}

type DeviceCallback = extern "system" fn(u64, *mut c_void, *const Device, u64, u32, u32);

#[derive(Clone, Copy)]
struct Registration {
    token: u64,
    /// One device's address, or 0 for any.
    device: usize,
    kind: u32,
    status: u32,
    context: usize,
    callback: DeviceCallback,
}

impl Registration {
    fn matches(&self, devices: &[Device; DEVICES], index: usize) -> bool {
        kind(index) & self.kind != 0
            && (self.device == 0 || self.device == &devices[index] as *const Device as usize)
    }

    fn event(&self, device: usize, timestamp: u64, current: u32, previous: u32) -> Event {
        Event {
            registration: *self,
            device,
            timestamp,
            current,
            previous,
        }
    }
}

struct Event {
    registration: Registration,
    device: usize,
    timestamp: u64,
    current: u32,
    previous: u32,
}

#[derive(Default)]
struct Slot {
    connected: bool,
    sequence: u64,
    history: VecDeque<Ref>,
}

struct State {
    slots: [Slot; DEVICES],
    callbacks: Vec<Registration>,
    /// Asynchronous enumerations, delivered by the next poll.
    pending: Vec<Event>,
    /// Device callbacks running now: token and thread.
    running: Vec<(u64, ThreadId)>,
    /// The title's looks at the stand-in pad.
    pace: Pace,
    unseen: Unseen,
    /// Mouse motion -> D-pad steps in pause/settings menus (native mode).
    menu_stepper: MenuStepper,
    /// Mouse motion -> held radial stick on Weapon / Radio Wheel (native mode).
    wheel_stick: WheelStick,
    /// Mouse motion -> the map screen's cursor, as distance (native mode).
    map_cursor: MapCursor,
    /// Latched mouse wheel notches (0x81 WheelUp, 0x82 WheelDown) so quick scrolls aren't lost.
    wheel_latch: Latch,
    /// Latched map zoom pulses from mouse wheel (1 = zoom in RT, 2 = zoom out LT).
    map_zoom_latch: Latch,
}

pub struct Hub {
    object: Object,
    devices: [Device; DEVICES],
    /// Apart from the state: XInput can be slow, and the title reads
    /// readings every frame.
    source: Mutex<Box<dyn Source>>,
    /// The title sees one pad ([`one_pad`]).
    one_pad: bool,
    state: Mutex<State>,
    /// A device callback returned.
    returned: Condvar,
}

fn lock<T: ?Sized>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// SAFETY: the back pointers are set before the hub is shared and never
// change; what changes sits behind the mutex or is atomic.
unsafe impl Send for Hub {}
// SAFETY: as above.
unsafe impl Sync for Hub {}

static START: LazyLock<Instant> = LazyLock::new(Instant::now);

/// (AnyXboxX) Whether the automatic A is down `run` after the start, with
/// `VICTORY_AUTO_A=<limit_s>`: a quarter of a second in every four, for
/// `limit_s` seconds (0: never).
fn auto_a_now(limit_s: u64, run: std::time::Duration) -> bool {
    run.as_secs() < limit_s && run.as_millis() % 4000 < 250
}

#[cfg(test)]
mod auto_a_tests {
    use std::time::Duration;

    #[test]
    fn auto_a_presses_a_quarter_second_in_four_until_the_limit() {
        assert!(super::auto_a_now(10, Duration::from_millis(100)));
        assert!(!super::auto_a_now(10, Duration::from_millis(300)));
        assert!(super::auto_a_now(10, Duration::from_millis(8_200)));
        assert!(!super::auto_a_now(10, Duration::from_millis(12_100)));
        assert!(!super::auto_a_now(0, Duration::from_millis(100)));
    }
}

/// Microseconds, the clock of every timestamp we hand out.
fn now() -> u64 {
    START.elapsed().as_micros() as u64
}

impl Hub {
    fn new(source: Box<dyn Source>, one_pad: bool) -> &'static Hub {
        let hub = Box::into_raw(Box::new(Hub {
            object: Object {
                vtable: &INPUT,
                hub: std::ptr::null(),
            },
            devices: std::array::from_fn(Device::new),
            source: Mutex::new(source),
            one_pad,
            state: Mutex::new(State {
                slots: Default::default(),
                callbacks: Vec::new(),
                pending: Vec::new(),
                running: Vec::new(),
                pace: Pace::default(),
                unseen: Unseen::default(),
                menu_stepper: MenuStepper::default(),
                wheel_stick: WheelStick::default(),
                map_cursor: MapCursor::default(),
                wheel_latch: Latch::default(),
                map_zoom_latch: Latch::default(),
            }),
            returned: Condvar::new(),
        }));
        // SAFETY: just allocated and never freed; nothing else sees it yet.
        unsafe {
            (*hub).object.hub = hub;
            for device in &mut (*hub).devices {
                device.hub = hub;
            }
            &*hub
        }
    }

    /// A hub over the host's input, polled from now on.
    fn start(source: Box<dyn Source>) -> &'static Hub {
        let hub = Hub::new(source, one_pad());
        hub.poll();
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(POLL);
                hub.poll();
            }
        });
        hub
    }

    fn state(&self) -> MutexGuard<'_, State> {
        lock(&self.state)
    }

    /// Reads the host once; device callbacks run on the calling thread.
    fn poll(&self) {
        let window = self.state().pace.interval();
        let (pads, keys, native, mouse) = {
            let mut source = lock(&self.source);
            let pads: [_; PADS] = std::array::from_fn(|slot| source.pad(slot));
            let wanted = pads.iter().all(Option::is_none);
            (pads, source.keys(), source.native_keys(), source.mouse(now(), wanted, window))
        };
        let events = self.state().poll(&self.devices, self.one_pad, pads, keys, native, &mouse);
        self.deliver(events);
    }

    /// Runs callbacks, never under our lock: they call back into us. One
    /// unregistered since the event was taken does not run, and
    /// `UnregisterCallback` waits for one that runs.
    fn deliver(&self, events: Vec<Event>) {
        let me = std::thread::current().id();
        for e in events {
            let r = e.registration;
            {
                let mut state = self.state();
                if !state.callbacks.iter().any(|c| c.token == r.token) {
                    continue;
                }
                state.running.push((r.token, me));
            }
            (r.callback)(
                r.token,
                r.context as *mut c_void,
                &self.devices[e.device],
                e.timestamp,
                e.current,
                e.previous,
            );
            let mut state = self.state();
            if let Some(i) = state.running.iter().position(|&x| x == (r.token, me)) {
                state.running.swap_remove(i);
            }
            self.returned.notify_all();
        }
    }

    fn index(&self, device: *const Device) -> Option<usize> {
        self.devices.iter().position(|d| std::ptr::eq(d, device))
    }
}

impl State {
    fn poll(
        &mut self,
        devices: &[Device; DEVICES],
        one_pad: bool,
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        native: Vec<KeyState>,
        mouse: &Mouse,
    ) -> Vec<Event> {
        // `VICTORY_NATIVE_INPUT=1`: keys and mouse buttons are the title's own keyboard input
        // (Vertex sends them as the game's actions, native-keys.txt); the stand-in pad keeps only
        // the mouse's motion, as the right stick. The mouse buttons reach the keyboard device as
        // F13 to F17 (left, right, middle, 4, 5).
        static NATIVE: LazyLock<bool> =
            LazyLock::new(|| std::env::var_os("VICTORY_NATIVE_INPUT").is_some_and(|v| v == "1"));
        let mouse_keys: Vec<KeyState> = if *NATIVE {
            mouse
                .buttons
                .iter()
                .filter_map(|&b| match b {
                    0x01 => Some((0x7c, 0x64)),
                    0x02 => Some((0x7d, 0x65)),
                    0x04 => Some((0x7e, 0x66)),
                    0x05 => Some((0x7f, 0x67)),
                    0x06 => Some((0x80, 0x68)),
                    _ => None,
                })
                .map(|(vk, scan)| KeyState { scan_code: scan, virtual_key: vk, ..Default::default() })
                .collect()
        } else {
            Vec::new()
        };
        // Native mode context routing (told by the loader from the game's own actions):
        // - Map screen: the mouse moves the map cursor as far as the mouse went (left stick,
        //   MapCursor), wheel zooms (RT/LT); a click accepts (waypoint) where that cursor is.
        //   `VICTORY_INPUT=legendary`: the mouse's camera stick moves it, as before.
        // - Other menus (pause/settings): mouse steps D-pad up/down/left/right cleanly without
        //   fighting WASD; wheel scrolls up/down via native WheelUp/WheelDown keys.
        // - Weapon/Radio Wheel: mouse drives a virtual radial stick (holds angle on right stick).
        // - Play: mouse drives crisp frame-locked camera look (right stick).
        #[cfg(windows)]
        let (in_menu, in_map, in_wheel) = if *NATIVE {
            (
                victory_loader::keyboard_events::IN_MENU.load(Ordering::Relaxed),
                victory_loader::keyboard_events::IN_MAP.load(Ordering::Relaxed),
                victory_loader::keyboard_events::IN_WHEEL.load(Ordering::Relaxed),
            )
        } else {
            (false, false, false)
        };
        #[cfg(not(windows))]
        let (in_menu, in_map, in_wheel) = (false, false, false);

        let now = now();
        let looks = LOOKS.load(Ordering::Relaxed);
        let instant_now = Instant::now();

        let mut wheel_keys: Vec<KeyState> = Vec::new();
        let mut map_zoom_triggers = (0.0f32, 0.0f32);
        if *NATIVE {
            let wheel_now: Vec<u32> = if !in_map {
                match mouse.wheel.cmp(&0) {
                    std::cmp::Ordering::Greater => vec![0x81],
                    std::cmp::Ordering::Less => vec![0x82],
                    std::cmp::Ordering::Equal => Vec::new(),
                }
            } else {
                Vec::new()
            };
            for vk in self.wheel_latch.report(&wheel_now, looks, instant_now) {
                let scan = if vk == 0x81 { 0x69 } else { 0x6a };
                wheel_keys.push(KeyState { scan_code: scan, virtual_key: vk as u8, ..Default::default() });
            }
            let zoom_now: Vec<u32> = if in_menu && in_map {
                match mouse.wheel.cmp(&0) {
                    std::cmp::Ordering::Greater => vec![1],
                    std::cmp::Ordering::Less => vec![2],
                    std::cmp::Ordering::Equal => Vec::new(),
                }
            } else {
                Vec::new()
            };
            for z in self.map_zoom_latch.report(&zoom_now, looks, instant_now) {
                if z == 1 {
                    map_zoom_triggers.1 = 1.0; // RT = zoom in
                } else if z == 2 {
                    map_zoom_triggers.0 = 1.0; // LT = zoom out
                }
            }
        }

        let menu_dpad = if *NATIVE && in_menu && !in_map {
            self.menu_stepper.step(now, mouse.raw)
        } else {
            self.menu_stepper.clear();
            0
        };
        // The map: the mouse's distance moves the title's map cursor as far, at any frame rate.
        let map_stick = if *NATIVE && in_menu && in_map && !legendary() {
            self.map_cursor.step(mouse.raw, binds::mouse_options().sensitivity)
        } else {
            self.map_cursor.clear();
            (0.0, 0.0)
        };
        let wheel_pos = if *NATIVE && in_wheel {
            self.wheel_stick.step(mouse.raw, binds::mouse_options().sensitivity)
        } else {
            self.wheel_stick.clear();
            (0.0, 0.0)
        };

        let motion_only = Mouse {
            buttons: Vec::new(),
            stick: mouse.stick,
            raw: mouse.raw,
            wheel: mouse.wheel,
        };
        // A tutorial can ask for a pad chord ("hold LB and press X to heal")
        // that native keyboard actions do not express. While the F4 walk
        // layout's LB key (Tab or Mouse4) is held, feed the whole F4 layout
        // to the stand-in pad as well, so the chord reaches the title. The
        // rest of the time only the A keys are forwarded, as before.
        let forward_pad = *NATIVE
            && binds::current_layout().iter().any(|&(vk, part)| {
                matches!(part, Part::Button(bit) if bit == LEFT_SHOULDER)
                    && (vk == TAB || vk == 0x05)
                    && pressed(&keys, &mouse, vk)
            });
        let (pad_keys, pad_mouse): (Vec<KeyState>, &Mouse) =
            if *NATIVE {
                // Native mode does not feed the stand-in pad from the keyboard.
                // Keep the keys the bindings file gives the A button (F4 rebinds
                // included), so the title's pad-only dialogs (store/network) can
                // be dismissed without leaving native input.
                if forward_pad {
                    (keys.clone(), &mouse)
                } else {
                    let a_keys: Vec<u8> = binds::current_layout()
                        .into_iter()
                        .filter_map(|(vk, part)| matches!(part, Part::Button(bit) if bit == A).then_some(vk))
                        .collect();
                    (keys.iter().copied().filter(|k| a_keys.contains(&k.virtual_key)).collect(), &motion_only)
                }
            } else {
                (keys.clone(), mouse)
            };
        let to_menu = |mut p: PadState| {
            // A wheel (weapon/emote/loadout pie) drives the right stick even
            // while the title also flags the pie as a menu; otherwise the
            // menu branch below zeroes the stick and the slice cannot move.
            if *NATIVE && in_wheel {
                (p.right_x, p.right_y) = wheel_pos;
            } else if *NATIVE && in_menu {
                if in_map {
                    (p.left_x, p.left_y) = if legendary() { (p.right_x, p.right_y) } else { map_stick };
                    p.left_trigger = p.left_trigger.max(map_zoom_triggers.0);
                    p.right_trigger = p.right_trigger.max(map_zoom_triggers.1);
                } else {
                    p.buttons |= menu_dpad;
                }
                (p.right_x, p.right_y) = (0.0, 0.0);
            }
            p
        };
        // The keyboard device sees the native-only keys and (native) the mouse buttons + wheel too;
        // the stand-in pad does not.
        let with_native = |keys: Vec<KeyState>| {
            let mut all = keys;
            let extra: Vec<KeyState> = native
                .iter()
                .chain(mouse_keys.iter())
                .chain(wheel_keys.iter())
                .filter(|n| !all.iter().any(|k| k.virtual_key == n.virtual_key))
                .copied()
                .collect();
            all.extend(extra);
            all
        };
        let mut events = std::mem::take(&mut self.pending);
        if one_pad {
            // The keyboard and mouse by the player's binds, taps kept until the
            // title has looked, together with every host pad.
            let layout = binds::layout(|vk| pressed(&pad_keys, pad_mouse, vk));
            let stand_in = self.unseen.add(to_menu(fallback(&pad_keys, pad_mouse, &layout)), now);
            let pad = pads.into_iter().flatten().fold(stand_in, merged);
            self.update(devices, FALLBACK, Some(Value::Pad(pad)), now, &mut events);
            self.update(devices, KEYBOARD, Some(Value::Keys(with_native(keys))), now, &mut events);
            return events;
        }
        let any_pad = pads.iter().any(Option::is_some);
        for (slot, pad) in pads.into_iter().enumerate() {
            self.update(devices, slot, pad.map(Value::Pad), now, &mut events);
        }
        let fallback = (!any_pad).then(|| {
            let layout = binds::layout(|vk| pressed(&pad_keys, pad_mouse, vk));
            Value::Pad(self.unseen.add(to_menu(fallback(&pad_keys, pad_mouse, &layout)), now))
        });
        self.update(devices, FALLBACK, fallback, now, &mut events);
        self.update(devices, KEYBOARD, Some(Value::Keys(with_native(keys))), now, &mut events);
        events
    }

    /// Records a device's state: a reading when it changed, callbacks when
    /// the device came or went.
    fn update(
        &mut self,
        devices: &[Device; DEVICES],
        index: usize,
        value: Option<Value>,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        let slot = &mut self.slots[index];
        let was = slot.connected;
        slot.connected = value.is_some();
        if let Some(value) = value
            && (!was || slot.history.back().is_none_or(|r| r.value != value))
        {
            slot.sequence += 1;
            if slot.history.len() == HISTORY {
                slot.history.pop_front();
            }
            slot.history.push_back(Ref::new(Reading {
                vtable: &READING,
                refs: AtomicU32::new(1),
                device: &devices[index],
                sequence: slot.sequence,
                timestamp: now,
                value,
            }));
        }
        if was != slot.connected {
            tracing::info!(device = index, connected = !was, "input device");
            let (current, previous) = if was {
                (0, STATUS_CONNECTED)
            } else {
                (STATUS_CONNECTED, 0)
            };
            events.extend(
                self.callbacks
                    .iter()
                    .filter(|r| r.matches(devices, index) && r.status & STATUS_CONNECTED != 0)
                    .map(|r| r.event(index, now, current, previous)),
            );
        }
    }
}

#[cfg(windows)]
fn host() -> Box<dyn Source> {
    Box::new(host::Host::default())
}

#[cfg(not(windows))]
fn host() -> Box<dyn Source> {
    struct Nothing;
    impl Source for Nothing {
        fn pad(&mut self, _: usize) -> Option<PadState> {
            None
        }
        fn keys(&mut self) -> Vec<KeyState> {
            Vec::new()
        }
        fn rumble(&mut self, _: usize, _: u16, _: u16) {}
    }
    Box::new(Nothing)
}

static HUB: LazyLock<&'static Hub> = LazyLock::new(|| Hub::start(host()));

type This = *const Object;
type Out = *mut *const c_void;

/// The DLL's only export (ordinal 1): the input object, static and shared.
pub extern "system" fn GameInputCreate(out: *mut This) -> HRESULT {
    tracing::info!("GameInputCreate");
    if out.is_null() {
        return E_INVALIDARG;
    }
    // SAFETY: checked non-null; the title passes room for a pointer.
    unsafe { out.write(&HUB.object) };
    S_OK
}

fn hub(this: This) -> &'static Hub {
    // SAFETY: `this` is a hub's object; hubs are never freed.
    unsafe { &*(*this).hub }
}

/// Clears a COM out pointer and returns `hr`.
fn fail(out: Out, hr: HRESULT) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null; the title passes room for a pointer.
        unsafe { out.write(std::ptr::null()) };
    }
    hr
}

/// Gives the title a reference to `reading`, or fails as with none.
fn hand(out: Out, reading: Option<&Ref>) -> HRESULT {
    match reading {
        _ if out.is_null() => E_INVALIDARG,
        Some(reading) => {
            // SAFETY: checked non-null; the title passes room for a pointer.
            unsafe { out.write(reading.share().cast()) };
            S_OK
        }
        None => fail(out, READING_NOT_FOUND),
    }
}

extern "system" fn no_interface(_: *const c_void, _iid: *const c_void, out: Out) -> HRESULT {
    tracing::warn!("input QueryInterface not implemented");
    fail(out, E_NOINTERFACE)
}
/// The input object and devices live as long as the process.
extern "system" fn add_ref(_: *const c_void) -> u32 {
    1
}

extern "system" fn timestamp(_: This) -> u64 {
    now()
}


/// Research (the in-game controls work): which title functions read input, and how often.
/// `VICTORY_INPUT_CALLERS=1` logs each distinct call chain (title `module+rva` frames) into
/// `GetCurrentReading` by kind, `GetKeyCount`, `GetKeyState` and `GetGamepadState`, again at
/// every power-of-two count, so a session shows whether the title reads the keyboard at all and
/// which of its functions turn readings into its own input state. Nothing runs without the switch.
mod callers {
    use std::sync::{Mutex, OnceLock};

    fn on() -> bool {
        static ON: OnceLock<bool> = OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_INPUT_CALLERS").is_some_and(|v| v == "1"))
    }

    #[inline(never)]
    pub(super) fn note(what: &'static str, kind: u32) {
        if !on() {
            return;
        }
        #[cfg(windows)]
        {
            use windows_sys::Win32::System::Diagnostics::Debug::RtlCaptureStackBackTrace;
            let mut frames = [std::ptr::null_mut(); 8];
            // SAFETY: fills at most `frames.len()` return addresses; skips this function and the
            // export that called it, so the first frame is the title's call site.
            let n = unsafe { RtlCaptureStackBackTrace(2, frames.len() as u32, frames.as_mut_ptr(), std::ptr::null_mut()) };
            let chain: Vec<_> = frames[..usize::from(n)].iter().map(|&f| victory_loader::locate(f as usize)).collect();
            let key = format!("{what} kind={kind:#x} at {}", chain.join(" < "));
            static SEEN: Mutex<Vec<(String, u64)>> = Mutex::new(Vec::new());
            let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
            let count = if let Some(e) = seen.iter_mut().find(|(k, _)| *k == key) {
                e.1 += 1;
                e.1
            } else if seen.len() < 64 {
                seen.push((key.clone(), 1));
                1
            } else {
                return;
            };
            if count.is_power_of_two() {
                tracing::info!(target: "input_callers", count, "{key}");
            }
        }
    }
}

extern "system" fn current_reading(
    this: This,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    LOOKS.fetch_add(1, Ordering::Relaxed);
    callers::note("GetCurrentReading", kind);
    let hub = hub(this);
    let mut state = hub.state();
    let newest = |i: usize| {
        state.slots[i]
            .history
            .back()
            .filter(|r| r.kind() & kind != 0)
    };
    let found = if device.is_null() {
        (0..DEVICES)
            .filter(|&i| state.slots[i].connected)
            .filter_map(newest)
            .max_by_key(|r| r.timestamp)
    } else {
        match hub.index(device) {
            None => return fail(out, E_INVALIDARG),
            Some(i) if !state.slots[i].connected => return fail(out, DEVICE_DISCONNECTED),
            Some(i) => newest(i),
        }
    };
    tracing::trace!(
        kind = format_args!("{kind:#x}"),
        device = ?hub.index(device),
        sequence = found.map(|r| r.sequence),
        "current reading"
    );
    let stand_in = found.is_some_and(|r| std::ptr::eq(r.device, &hub.devices[FALLBACK]));
    let hr = hand(out, found);
    if stand_in && hr == S_OK {
        let now = now();
        state.pace.look(now);
        state.unseen.looked(now);
        mouse::note_pad_frame(now);
    }
    hr
}

/// The reading after (`forward`) or before `reference` on its device.
fn relative(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
    forward: bool,
) -> HRESULT {
    if reference.is_null() {
        return fail(out, E_INVALIDARG);
    }
    let hub = hub(this);
    // SAFETY: a reading we handed out and the title still holds.
    let reference = unsafe { &*reference };
    // shortcut: with no device given only the reference's device is walked,
    // not every device's readings in time order; the title walks
    // only keyboard readings (one device) and the current pad's previous one.
    let Some(index) = hub.index(reference.device) else {
        return fail(out, E_INVALIDARG);
    };
    if !device.is_null() && !std::ptr::eq(device, reference.device) {
        return fail(out, E_INVALIDARG);
    }
    let state = hub.state();
    let history = &state.slots[index].history;
    if history
        .front()
        .is_none_or(|oldest| reference.sequence < oldest.sequence)
    {
        return fail(out, REFERENCE_TOO_OLD);
    }
    let wanted = |r: &&Ref| r.kind() & kind != 0;
    let found = if forward {
        history
            .iter()
            .filter(|r| r.sequence > reference.sequence)
            .find(wanted)
    } else {
        history
            .iter()
            .rev()
            .filter(|r| r.sequence < reference.sequence)
            .find(wanted)
    };
    hand(out, found)
}
extern "system" fn next_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, true)
}
extern "system" fn previous_reading(
    this: This,
    reference: *const Reading,
    kind: u32,
    device: *const Device,
    out: Out,
) -> HRESULT {
    relative(this, reference, kind, device, out, false)
}
/// The device's reading at `time`, among those still kept.
extern "system" fn temporal_reading(
    this: This,
    time: u64,
    device: *const Device,
    out: Out,
) -> HRESULT {
    let hub = hub(this);
    let Some(index) = hub.index(device) else {
        return fail(out, E_INVALIDARG);
    };
    let state = hub.state();
    let history = &state.slots[index].history;
    hand(out, history.iter().rev().find(|r| r.timestamp <= time))
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);

fn token(out: *mut u64) -> HRESULT {
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(NEXT_TOKEN.fetch_add(1, Ordering::Relaxed)) };
    }
    S_OK
}

// shortcut: reading callbacks never run; the title registers none
// (it polls).
extern "system" fn register_reading(
    _: This,
    _device: *const c_void,
    _kind: u32,
    _threshold: f32,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    tracing::warn!("input reading callbacks are never called");
    token(out)
}

/// Device callbacks run on our poll thread when a device comes or goes.
/// Enumeration reports the devices already there: blocking on the caller's
/// thread before we return (the title registers holding a lock its callback
/// takes again), asynchronous on the next poll.
extern "system" fn register_device(
    this: This,
    device: *const Device,
    kind: u32,
    status: u32,
    enumeration: u32,
    context: *mut c_void,
    callback: Option<DeviceCallback>,
    out: *mut u64,
) -> HRESULT {
    let Some(callback) = callback else {
        return E_INVALIDARG;
    };
    let hub = hub(this);
    let registration = Registration {
        token: NEXT_TOKEN.fetch_add(1, Ordering::Relaxed),
        device: device as usize,
        kind,
        status,
        context: context as usize,
        callback,
    };
    let mut found = Vec::new();
    {
        let mut state = hub.state();
        if enumeration != 0 && status & STATUS_CONNECTED != 0 {
            let now = now();
            found = (0..DEVICES)
                .filter(|&i| state.slots[i].connected && registration.matches(&hub.devices, i))
                .map(|i| registration.event(i, now, STATUS_CONNECTED, 0))
                .collect();
        }
        tracing::info!(
            kind = format_args!("{kind:#x}"),
            enumeration,
            devices = found.len(),
            "input device callback"
        );
        state.callbacks.push(registration);
        if enumeration == ASYNC_ENUMERATION {
            state.pending.append(&mut found);
        }
    }
    if !out.is_null() {
        // SAFETY: checked non-null.
        unsafe { out.write(registration.token) };
    }
    hub.deliver(found);
    S_OK
}
/// Guide button and keyboard layout callbacks: neither ever changes here.
extern "system" fn register_other(
    _: This,
    _device: *const c_void,
    _context: *mut c_void,
    _callback: *const c_void,
    out: *mut u64,
) -> HRESULT {
    token(out)
}

fn forget(this: This, token: u64) {
    let mut state = hub(this).state();
    state.callbacks.retain(|r| r.token != token);
    state.pending.retain(|e| e.registration.token != token);
}
extern "system" fn stop_callback(this: This, token: u64) {
    forget(this, token);
}
/// Stops the callback, then waits up to `timeout` µs for a call of it that
/// is running; false on time-out, or from inside that callback (it cannot
/// wait for itself), as documented. Either way it is never called again.
extern "system" fn unregister_callback(this: This, token: u64, timeout: u64) -> bool {
    forget(this, token);
    let hub = hub(this);
    let me = std::thread::current().id();
    let deadline = Instant::now().checked_add(Duration::from_micros(timeout));
    let mut state = hub.state();
    loop {
        let running = state.running.iter().filter(|r| r.0 == token);
        if running.clone().any(|r| r.1 == me) {
            return false;
        }
        if running.count() == 0 {
            return true;
        }
        state = match deadline {
            None => hub
                .returned
                .wait(state)
                .unwrap_or_else(PoisonError::into_inner),
            Some(deadline) => {
                let Some(left) = deadline.checked_duration_since(Instant::now()) else {
                    return false;
                };
                let waited = hub.returned.wait_timeout(state, left);
                waited.unwrap_or_else(PoisonError::into_inner).0
            }
        };
    }
}

/// Dispatcher and aggregate device: no title of ours asks for them.
extern "system" fn create_dispatcher(_: This, out: Out) -> HRESULT {
    tracing::warn!("input dispatcher not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn create_aggregate(_: This, _kind: u32, out: Out) -> HRESULT {
    tracing::warn!("aggregate input device not implemented");
    fail(out, E_NOTIMPL)
}
extern "system" fn find_by_id(this: This, id: *const [u8; 32], out: Out) -> HRESULT {
    if id.is_null() || out.is_null() {
        return fail(out, E_INVALIDARG);
    }
    // SAFETY: checked non-null; the title passes a device id.
    let id = unsafe { &*id };
    match hub(this).devices.iter().find(|d| d.info.id == *id) {
        Some(device) => {
            // SAFETY: checked non-null.
            unsafe { out.write((device as *const Device).cast()) };
            S_OK
        }
        None => fail(out, DEVICE_NOT_FOUND),
    }
}
/// Lookup by object, platform handle or platform string: our devices have
/// none of these.
extern "system" fn find_device(_: This, _value: *const c_void, out: Out) -> HRESULT {
    fail(out, DEVICE_NOT_FOUND)
}
extern "system" fn enable_oem_device(
    _: This,
    _vendor: u16,
    _product: u16,
    _interface: u8,
    _collection: u8,
) -> HRESULT {
    S_OK
}
extern "system" fn set_focus_policy(_: This, _policy: u32) {}

static INPUT: Table<22> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    timestamp as *const (),           // 0x18
    current_reading as *const (),     // 0x20
    next_reading as *const (),        // 0x28
    previous_reading as *const (),    // 0x30
    temporal_reading as *const (),    // 0x38
    register_reading as *const (),    // 0x40
    register_device as *const (),     // 0x48
    register_other as *const (),      // 0x50 guide button
    register_other as *const (),      // 0x58 keyboard layout
    stop_callback as *const (),       // 0x60
    unregister_callback as *const (), // 0x68
    create_dispatcher as *const (),   // 0x70
    create_aggregate as *const (),    // 0x78
    find_by_id as *const (),          // 0x80
    find_device as *const (),         // 0x88 by object
    find_device as *const (),         // 0x90 by platform handle
    find_device as *const (),         // 0x98 by platform string
    enable_oem_device as *const (),   // 0xa0
    set_focus_policy as *const (),    // 0xa8
]);

extern "system" fn device_info(this: *const Device) -> *const DeviceInfo {
    // SAFETY: one of our devices.
    unsafe { &(*this).info }
}
extern "system" fn device_status(this: *const Device) -> u32 {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    if device.hub().state().slots[device.index].connected {
        STATUS_CONNECTED
    } else {
        0
    }
}
// shortcut: trigger motors are dropped (XInput has none). The host API that
// drives them without a redistributable is Windows.Gaming.Input (WinRT
// `Gamepad.Vibration`), which needs WinRT bindings this crate lacks outside
// diagnostics builds; the title sends trigger levels in slot 0x50.
extern "system" fn set_rumble(this: *const Device, params: *const [f32; 4]) {
    // SAFETY: one of our devices.
    let device = unsafe { &*this };
    let one_pad = device.hub().one_pad;
    if device.index >= PADS && !(one_pad && device.index == FALLBACK) {
        return;
    }
    let [low, high, ..] = if params.is_null() {
        [0.0; 4]
    } else {
        // SAFETY: checked non-null; four motor levels.
        unsafe { *params }
    };
    let speed = |level: f32| (level.clamp(0.0, 1.0) * f32::from(u16::MAX)) as u16;
    let mut source = lock(&device.hub().source);
    if one_pad {
        // The one pad is every host pad.
        for slot in 0..PADS {
            if source.pad(slot).is_some() {
                source.rumble(slot, speed(low), speed(high));
            }
        }
    } else {
        source.rumble(device.index, speed(low), speed(high));
    }
}
extern "system" fn unsupported<const SLOT: usize>(_: *const c_void) -> HRESULT {
    tracing::warn!(
        slot = format_args!("{SLOT:#x}"),
        "input device method not implemented"
    );
    E_NOTIMPL
}

static DEVICE: Table<21> = Table([
    no_interface as *const (),        // 0x00
    add_ref as *const (),             // 0x08 AddRef
    add_ref as *const (),             // 0x10 Release
    device_info as *const (),         // 0x18
    device_status as *const (),       // 0x20
    unsupported::<0x28> as *const (), // battery
    unsupported::<0x30> as *const (), // force feedback
    unsupported::<0x38> as *const (), //
    unsupported::<0x40> as *const (), //
    unsupported::<0x48> as *const (), // haptics
    set_rumble as *const (),          // 0x50
    unsupported::<0x58> as *const (), // input synchronization
    unsupported::<0x60> as *const (), //
    unsupported::<0x68> as *const (), // power off
    unsupported::<0x70> as *const (), // raw device access
    unsupported::<0x78> as *const (), //
    unsupported::<0x80> as *const (), //
    unsupported::<0x88> as *const (), //
    unsupported::<0x90> as *const (), //
    unsupported::<0x98> as *const (), //
    unsupported::<0xa0> as *const (), //
]);

fn reading<'a>(this: *const Reading) -> &'a Reading {
    // SAFETY: a reading we handed out and the title still holds.
    unsafe { &*this }
}
extern "system" fn reading_add_ref(this: *const Reading) -> u32 {
    reading(this).refs.fetch_add(1, Ordering::Relaxed) + 1
}
extern "system" fn reading_release(this: *const Reading) -> u32 {
    let left = reading(this).refs.fetch_sub(1, Ordering::AcqRel) - 1;
    if left == 0 {
        // SAFETY: the last reference is gone; `Ref::new` boxed it.
        drop(unsafe { Box::from_raw(this.cast_mut()) });
    }
    left
}
extern "system" fn input_kind(this: *const Reading) -> u32 {
    reading(this).kind()
}
extern "system" fn sequence_number(this: *const Reading, kind: u32) -> u64 {
    let reading = reading(this);
    if reading.kind() & kind != 0 {
        reading.sequence
    } else {
        0
    }
}
extern "system" fn reading_timestamp(this: *const Reading) -> u64 {
    reading(this).timestamp
}
extern "system" fn reading_device(this: *const Reading, out: *mut *const Device) {
    if !out.is_null() {
        // SAFETY: checked non-null; devices need no reference.
        unsafe { out.write(reading(this).device) };
    }
}
extern "system" fn key_count(this: *const Reading) -> u32 {
    callers::note("GetKeyCount", 0);
    match &reading(this).value {
        Value::Keys(keys) => keys.len() as u32,
        Value::Pad(_) => 0,
    }
}
extern "system" fn key_state(this: *const Reading, count: u32, out: *mut KeyState) -> u32 {
    callers::note("GetKeyState", 0);
    let Value::Keys(keys) = &reading(this).value else {
        return 0;
    };
    if out.is_null() {
        return 0;
    }
    let n = keys.len().min(count as usize);
    // SAFETY: the title passes room for `count` keys.
    unsafe { std::ptr::copy_nonoverlapping(keys.as_ptr(), out, n) };
    n as u32
}
extern "system" fn gamepad_state(this: *const Reading, out: *mut PadState) -> bool {
    callers::note("GetGamepadState", 0);
    if out.is_null() {
        return false;
    }
    let (state, is_gamepad) = match &reading(this).value {
        Value::Pad(state) => (*state, true),
        Value::Keys(_) => (PadState::default(), false),
    };
    // SAFETY: the title passes writable storage for the state.
    unsafe { out.write(state) };
    is_gamepad
}
/// Kinds our devices do not have: no count, no state.
extern "system" fn nothing(_: *const c_void) -> usize {
    0
}

static READING: Table<25> = Table([
    no_interface as *const (),      // 0x00
    reading_add_ref as *const (),   // 0x08
    reading_release as *const (),   // 0x10
    input_kind as *const (),        // 0x18
    sequence_number as *const (),   // 0x20
    reading_timestamp as *const (), // 0x28
    reading_device as *const (),    // 0x30
    nothing as *const (),           // 0x38 raw report
    nothing as *const (),           // 0x40 controller axes, buttons, switches
    nothing as *const (),           // 0x48
    nothing as *const (),           // 0x50
    nothing as *const (),           // 0x58
    nothing as *const (),           // 0x60
    nothing as *const (),           // 0x68
    key_count as *const (),         // 0x70
    key_state as *const (),         // 0x78
    nothing as *const (),           // 0x80 mouse
    nothing as *const (),           // 0x88 touch
    nothing as *const (),           // 0x90
    nothing as *const (),           // 0x98 motion
    nothing as *const (),           // 0xa0 arcade stick
    nothing as *const (),           // 0xa8 flight stick
    gamepad_state as *const (),     // 0xb0
    nothing as *const (),           // 0xb8 racing wheel
    nothing as *const (),           // 0xc0 UI navigation
]);

/// Which input the title gets: this module's (legendary's native keyboard and
/// mouse, keys.txt, DualSense; the default), or Coasting's earlier one
/// (`VICTORY_INPUT=coasting`, also chosen by its own switches
/// `VICTORY_PC_CONTROLS=1` and `VICTORY_KBM_PC=1`): mouse look taken on focus
/// and toggled with F2, F6 or `, `VICTORY_KEYBINDS`, `VICTORY_KEY_STEER_MS`.
/// `VICTORY_INPUT=legendary`: the native keyboard and mouse as legendary had them (276e1ec0),
/// without what Vertex added later: the map cursor by the mouse's distance, Windows-key
/// combinations kept from the title, the Controls menu (F4), and in the loader the modifier
/// combinations and directions written in native-keys.txt.
pub(crate) fn legendary() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = std::env::var("VICTORY_INPUT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("legendary"));
        if on {
            tracing::info!("input: legendary's native keyboard and mouse (VICTORY_INPUT=legendary)");
        }
        on
    });
    *ON
}

pub(crate) fn coasting() -> bool {
    static ON: LazyLock<bool> = LazyLock::new(|| {
        let on = |name: &str| std::env::var(name).is_ok_and(|v| v.trim() == "1");
        let on = std::env::var("VICTORY_INPUT").is_ok_and(|v| v.trim().eq_ignore_ascii_case("coasting"))
            || on("VICTORY_PC_CONTROLS")
            || on("VICTORY_KBM_PC");
        if on {
            tracing::info!("input: Coasting's (VICTORY_INPUT=coasting)");
        }
        on
    });
    *ON
}

pub(crate) fn module() -> HleModule {
    let create = if coasting() {
        super::gameinput_coasting::GameInputCreate as *const () as usize
    } else {
        GameInputCreate as *const () as usize
    };
    HleModule {
        name: "gameinput",
        dlls: &["gameinput.dll"],
        // Titles import it by ordinal only.
        exports: vec![HleExport {
            name: "#1",
            address: create,
        }],
    }
}

/// Host input: XInput pads, then PS5 pads, the keyboard while our process
/// has focus.
#[cfg(windows)]
mod host {
    use std::time::{Duration, Instant};

    use windows_sys::Win32::System::Threading::GetCurrentProcessId;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        GetAsyncKeyState, MAPVK_VK_TO_VSC_EX, MapVirtualKeyW,
    };
    use windows_sys::Win32::UI::Input::XboxController::{
        XINPUT_GAMEPAD, XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_BACK,
        XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT, XINPUT_GAMEPAD_DPAD_RIGHT,
        XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER, XINPUT_GAMEPAD_LEFT_THUMB,
        XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_RIGHT_THUMB, XINPUT_GAMEPAD_START,
        XINPUT_GAMEPAD_X, XINPUT_GAMEPAD_Y, XINPUT_STATE, XINPUT_VIBRATION, XInputGetState,
        XInputSetState,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };

    use super::*;

    /// Asking XInput about an empty slot is slow; look again this often.
    const EMPTY_SLOT_RECHECK: Duration = Duration::from_secs(1);

    const BUTTONS: [(u16, u32); 14] = [
        (XINPUT_GAMEPAD_START, MENU),
        (XINPUT_GAMEPAD_BACK, VIEW),
        (XINPUT_GAMEPAD_A, A),
        (XINPUT_GAMEPAD_B, B),
        (XINPUT_GAMEPAD_X, X),
        (XINPUT_GAMEPAD_Y, Y),
        (XINPUT_GAMEPAD_DPAD_UP, UP),
        (XINPUT_GAMEPAD_DPAD_DOWN, DOWN),
        (XINPUT_GAMEPAD_DPAD_LEFT, LEFT),
        (XINPUT_GAMEPAD_DPAD_RIGHT, RIGHT),
        (XINPUT_GAMEPAD_LEFT_SHOULDER, LEFT_SHOULDER),
        (XINPUT_GAMEPAD_RIGHT_SHOULDER, RIGHT_SHOULDER),
        (XINPUT_GAMEPAD_LEFT_THUMB, LEFT_STICK),
        (XINPUT_GAMEPAD_RIGHT_THUMB, RIGHT_STICK),
    ];

    /// Raw values, no dead zone: titles apply their own.
    pub(super) fn convert(pad: &XINPUT_GAMEPAD) -> PadState {
        let stick = |v: i16| (f32::from(v) / 32767.0).max(-1.0);
        PadState {
            buttons: BUTTONS
                .iter()
                .filter(|(host, _)| pad.wButtons & host != 0)
                .fold(0, |all, (_, bit)| all | bit),
            left_trigger: f32::from(pad.bLeftTrigger) / 255.0,
            right_trigger: f32::from(pad.bRightTrigger) / 255.0,
            left_x: stick(pad.sThumbLX),
            left_y: stick(pad.sThumbLY),
            right_x: stick(pad.sThumbRX),
            right_y: stick(pad.sThumbRY),
        }
    }

    #[derive(Default)]
    pub(super) struct Host {
        empty_until: [Option<Instant>; PADS],
        /// The input snapshot for this poll and the HID connection owning each slot.
        pads: [Option<PadState>; PADS],
        hid_slots: [Option<u64>; PADS],
        mouse: mouse::Host,
        /// Key presses the title has not seen yet ([`Latch`]).
        keys: Latch,
        /// Button presses, per pad.
        buttons: [Latch; PADS],
        /// Until when a Windows key counts as held (Vertex 56f395e1): Win+<key> shortcuts of
        /// the system or an overlay (Win+G, Win+Shift+S, Win+Alt+V) never leak `<key>` into the
        /// title, even when Win is let go a moment before `<key>`.
        win_suppressed_until: Option<Instant>,
    }

    impl Host {
        fn xinput(&mut self, slot: usize) -> Option<PadState> {
            if self.empty_until[slot].is_some_and(|until| Instant::now() < until) {
                return None;
            }
            let mut state = XINPUT_STATE::default();
            // SAFETY: room for the state.
            if unsafe { XInputGetState(slot as u32, &mut state) } != 0 {
                self.empty_until[slot] = Some(Instant::now() + EMPTY_SLOT_RECHECK);
                return None;
            }
            self.empty_until[slot] = None;
            Some(convert(&state.Gamepad))
        }
    }

    impl Source for Host {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            if slot == 0 {
                let xinput = std::array::from_fn(|slot| self.xinput(slot));
                self.pads = super::dualsense::slots(
                    super::dualsense::mode(),
                    xinput,
                    &mut self.hid_slots,
                    super::dualsense::pads,
                );
            }
            // The first connected pad's buttons, not this slot's: the title
            // polls empty slots too, and 0 from one would hide another's. The
            // HLE's bits are the console's; the menu's chords name XInput's.
            let buttons = self.pads.iter().flatten().next().map_or(0, |pad| {
                BUTTONS
                    .iter()
                    .filter(|(_, bit)| pad.buttons & bit != 0)
                    .fold(0, |all, &(host, _)| all | host)
            });
            static LAST_PAD: AtomicU32 = AtomicU32::new(0);
            if LAST_PAD.swap(u32::from(buttons), Ordering::Relaxed) != u32::from(buttons) {
                tracing::info!(buttons = format_args!("{buttons:#06x}"), "settings menu: pad snapshot");
            }
            victory_gpu::external::pad_buttons(buttons);
            // The F1 settings menu takes the pad while it is open, as it takes
            // the keyboard: its chords and navigation never reach the title.
            if victory_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
                self.pads[slot]?;
                return Some(PadState::default());
            }
            // Without focus a pad reads as connected and untouched
            // (`VICTORY_PAD_FOCUS=1`, off; from Coasting): no input from a pad
            // meant for another program, and no controller-lost screen.
            if pad_needs_focus() && !focused() {
                self.pads[slot]?;
                return Some(PadState::default());
            }
            let mut pad = self.pads[slot]?;
            // A runtime chord (LB+RB + Start/Y/D-pad) drives our menu; the
            // title does not see its second button. (The menu's own query
            // reads XInput and still gets it.)
            const CHORD: u32 =
                (XINPUT_GAMEPAD_LEFT_SHOULDER | XINPUT_GAMEPAD_RIGHT_SHOULDER) as u32;
            const CHORD_BUTTONS: u32 = (XINPUT_GAMEPAD_START
                | XINPUT_GAMEPAD_Y
                | XINPUT_GAMEPAD_DPAD_UP
                | XINPUT_GAMEPAD_DPAD_DOWN) as u32;
            if pad.buttons & CHORD == CHORD {
                pad.buttons &= !CHORD_BUTTONS;
            }
            // A button tapped between two of the title's looks stays down
            // until it has looked.
            let down: Vec<u32> = (0..32).filter(|bit| pad.buttons & (1 << bit) != 0).collect();
            let looks = LOOKS.load(Ordering::Relaxed);
            pad.buttons = self.buttons[slot]
                .report(&down, looks, Instant::now())
                .into_iter()
                .fold(0, |all, bit| all | (1 << bit));
            // The scripted keys (`VICTORY_KEYS_FILE` and `VICTORY_KEYS`)
            // also press the first pad's buttons, by the stand-in pad's
            // binds: with a real pad connected the stand-in is not there,
            // and a title that listens to the pad (the title's start screen)
            // saw nothing.
            if slot == 0 {
                let mut asked = asked_keys();
                asked.extend(scripted());
                for vk in asked {
                    for (key, part) in super::binds::layout(|_| false) {
                        if let (true, super::Part::Button(button)) = (key == vk, part) {
                            pad.buttons |= button;
                        }
                    }
                }
            }
            Some(pad)
        }

        fn keys(&mut self) -> Vec<KeyState> {
            // The F1 settings menu and the F4 Controls menu take the keyboard while shown.
            if victory_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || super::menu::OPEN.load(Ordering::Relaxed) {
                return Vec::new();
            }
            let mut down = asked_keys();
            down.extend(scripted());
            if focused() {
                let now = Instant::now();
                // SAFETY: plain queries of the left and right Windows keys.
                let win_down = !super::legendary() && unsafe { GetAsyncKeyState(0x5B) < 0 || GetAsyncKeyState(0x5C) < 0 };
                if win_down {
                    self.win_suppressed_until = Some(now + Duration::from_millis(250));
                }
                let win_suppressed = win_down || self.win_suppressed_until.is_some_and(|until| now < until);
                // Left/right modifier keys only, as devices report them; no
                // mouse buttons (below 0x08; `mouse` has them).
                let held: Vec<u8> = if win_suppressed {
                    Vec::new()
                } else {
                    (0x08..=0xFE_u8)
                        .filter(|vk| !(0x10..=0x12).contains(vk) && !down.contains(vk))
                        // SAFETY: plain queries.
                        .filter(|&vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0)
                        .collect()
                };
                // A key tapped between two of the title's looks stays down
                // until it has looked.
                let held: Vec<u32> = held.into_iter().map(u32::from).collect();
                let looks = LOOKS.load(Ordering::Relaxed);
                let latched = self.keys.report(&held, looks, now);
                for vk in latched.into_iter().map(|vk| vk as u8) {
                    if !down.contains(&vk) {
                        down.push(vk);
                    }
                }
            }
            // (AnyXboxX) `VICTORY_AUTO_A=<seconds>`: for that long after the start, Enter
            // (the stand-in pad's A) is down for a quarter of a second in every four,
            // whether or not the window has focus: a launch gets through the title's
            // "press A" screens without the focus being taken from what the user does.
            static AUTO_A: LazyLock<u64> = LazyLock::new(|| {
                std::env::var("VICTORY_AUTO_A").ok().and_then(|v| v.trim().parse().ok()).unwrap_or(0)
            });
            if super::auto_a_now(*AUTO_A, super::START.elapsed()) && !down.contains(&0x0D) {
                down.push(0x0D);
            }
            down.into_iter()
                .map(|vk| KeyState {
                    scan_code: vk_scan_code(vk),
                    virtual_key: vk,
                    // shortcut: no characters (code point 0);
                    // the title reads scan codes and virtual keys only.
                    ..Default::default()
                })
                .collect()
        }

        fn native_keys(&mut self) -> Vec<KeyState> {
            native_asked()
                .into_iter()
                .map(|vk| KeyState {
                    scan_code: vk_scan_code(vk),
                    virtual_key: vk,
                    ..Default::default()
                })
                .collect()
        }

        fn mouse(&mut self, now: u64, wanted: bool, window: Duration) -> Mouse {
            // Nor the mouse while either menu is shown.
            if victory_gpu::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) || super::menu::OPEN.load(Ordering::Relaxed) {
                return Mouse::default();
            }
            self.mouse.poll(now, wanted, window)
        }

        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            // A pad read over HID takes it there (a USB DualSense;
            // `VICTORY_DUALSENSE_RUMBLE=0`: not).
            if let Some(id) = self.hid_slots[slot] {
                super::dualsense::set_motors(id, low, high);
                return;
            }
            let speeds = XINPUT_VIBRATION {
                wLeftMotorSpeed: low,
                wRightMotorSpeed: high,
            };
            // SAFETY: a valid vibration; an empty slot just fails.
            unsafe { XInputSetState(slot as u32, &speeds) };
        }
    }

    /// Scan code for a virtual key, ensuring extended navigation keys carry the `0xE000` prefix
    /// that RAGE's keyboard mapper (`0x1443A1F60`) requires to tell Arrow/Nav keys from Numpad keys.
    fn vk_scan_code(vk: u8) -> u32 {
        // SAFETY: plain query.
        let sc = unsafe { MapVirtualKeyW(u32::from(vk), MAPVK_VK_TO_VSC_EX) };
        match vk {
            0x21..=0x28 | 0x2D | 0x2E => sc | 0xE000,
            _ => sc,
        }
    }

    /// A key's virtual-key code: a letter, a digit, or `Enter`, `Esc`,
    /// `Tab`, `Back`, `Up`, `Down`, `Left`, `Right` (the stand-in pad's
    /// table maps them to buttons).
    fn key_code(key: &str) -> Option<u8> {
        Some(match key {
            "Enter" => 0x0D,
            "Esc" => 0x1B,
            "Tab" => 0x09,
            "Back" => 0x08,
            "Up" => 0x26,
            "Down" => 0x28,
            "Left" => 0x25,
            "Right" => 0x27,
            "Space" => 0x20,
            "LShift" => 0xA0,
            "LCtrl" => 0xA2,
            k if k.starts_with("0x") => u8::from_str_radix(&k[2..], 16).ok()?,
            k if k.len() == 1 && k.as_bytes()[0].is_ascii_alphanumeric() => {
                k.as_bytes()[0].to_ascii_uppercase()
            }
            _ => return None,
        })
    }

    /// Test aid: `VICTORY_KEYS_FILE=<file>`. A script writes lines
    /// `<key> <seconds>` into the file (keys as [`key_code`] names them);
    /// the next look, at most 50 ms later, holds each key that long, focus
    /// or not, and removes the file. A measuring script can then answer
    /// what is on screen (the account screen's prompt, a turn of the
    /// camera) while someone else uses the desktop. Unset: nothing is read.
    fn asked_keys() -> Vec<u8> {
        /// The file, and the name it is taken to before it is read ([`take`]).
        static FILE: LazyLock<Option<(std::path::PathBuf, std::path::PathBuf)>> =
            LazyLock::new(|| {
                let file = std::env::var_os("VICTORY_KEYS_FILE")?;
                let mut taken = file.clone();
                taken.push(".taken");
                Some((file.into(), taken.into()))
            });
        /// Keys held, until when; when the file was last looked at.
        type Held = (Vec<(Instant, u8)>, Option<Instant>);
        static HELD: Mutex<Held> = Mutex::new((Vec::new(), None));
        let Some((file, taken)) = &*FILE else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        let due = held
            .1
            .is_none_or(|last| now.duration_since(last) >= Duration::from_millis(50));
        if due {
            held.1 = Some(now);
            if let Some(text) = take(file, taken) {
                held.0.extend(asked(&text, now));
            }
        }
        held.0.retain(|&(until, _)| until > now);
        held.0.iter().map(|&(_, vk)| vk).collect()
    }

    /// Research: `VICTORY_NATIVE_KEYS_FILE=<file>`, lines `<key> <seconds>` as in
    /// [`asked_keys`] (a key may also be `0x..`, any virtual-key code), held for the title's
    /// keyboard device only, never pressed on the stand-in pad.
    fn native_asked() -> Vec<u8> {
        static FILE: LazyLock<Option<(std::path::PathBuf, std::path::PathBuf)>> = LazyLock::new(|| {
            let file = std::env::var_os("VICTORY_NATIVE_KEYS_FILE")?;
            let mut taken = file.clone();
            taken.push(".taken");
            Some((file.into(), taken.into()))
        });
        static HELD: Mutex<(Vec<(Instant, u8)>, Option<Instant>)> = Mutex::new((Vec::new(), None));
        let Some((file, taken)) = &*FILE else {
            return Vec::new();
        };
        let now = Instant::now();
        let mut held = HELD.lock().unwrap_or_else(PoisonError::into_inner);
        if held.1.is_none_or(|last| now.duration_since(last) >= Duration::from_millis(50)) {
            held.1 = Some(now);
            if let Some(text) = take(file, taken) {
                let keys = asked(&text, now);
                tracing::info!(keys = keys.len(), "native-only keys asked");
                held.0.extend(keys);
            }
        }
        held.0.retain(|&(until, _)| until > now);
        held.0.iter().map(|&(_, vk)| vk).collect()
    }

    /// What the keys file holds, taken away: it is first renamed to `taken`
    /// (one step), then read and removed there. A batch the script moves in
    /// after the rename is a new file at `file`, read by the next look; read
    /// and removed by name, it could be removed unread between the two.
    fn take(file: &std::path::Path, taken: &std::path::Path) -> Option<String> {
        std::fs::rename(file, taken).ok()?;
        let text = std::fs::read_to_string(taken);
        let _ = std::fs::remove_file(taken);
        text.ok()
    }

    /// The keys of a [`asked_keys`] file read at `now`: each with the time
    /// it is held until. Lines that do not read as `<key> <seconds>` are
    /// left out.
    fn asked(text: &str, now: Instant) -> Vec<(Instant, u8)> {
        text.lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let vk = key_code(words.next()?)?;
                let long = Duration::try_from_secs_f64(words.next()?.parse().ok()?).ok()?;
                Some((now + long, vk))
            })
            .collect()
    }

    /// Debugging aid: `VICTORY_KEYS=<seconds>:<key>,...` holds each key for
    /// 0.2 s that long after input starts (`<from>-<to>:<key>`: all that
    /// time), with or without focus. A key is a
    /// letter, a digit, or `Enter`, `Esc`, `Tab`, `Back`, `Up`, `Down`,
    /// `Left`, `Right` (the stand-in pad's table maps them to buttons).
    fn scripted() -> Vec<u8> {
        static SCRIPT: LazyLock<(Instant, Vec<(Duration, Duration, u8)>)> = LazyLock::new(|| {
            let list = std::env::var("VICTORY_KEYS").unwrap_or_default();
            let keys = list.split(',').filter_map(|entry| {
                let (at, key) = entry.split_once(':')?;
                let vk = key_code(key.trim())?;
                let time = |t: &str| Duration::try_from_secs_f64(t.trim().parse().ok()?).ok();
                let (from, to) = match at.split_once('-') {
                    Some((from, to)) => (time(from)?, time(to)?),
                    None => (time(at)?, time(at)? + Duration::from_millis(200)),
                };
                Some((from, to, vk))
            });
            (Instant::now(), keys.collect())
        });
        let (start, keys) = &*SCRIPT;
        let now = start.elapsed();
        keys.iter()
            .filter(|&&(from, to, _)| (from..to).contains(&now))
            .map(|&(_, _, vk)| vk)
            .collect()
    }

    /// Whether pads are read only while our window has focus
    /// (`VICTORY_PAD_FOCUS=1`; off by default, as the console reads pads).
    fn pad_needs_focus() -> bool {
        static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        *ON.get_or_init(|| std::env::var_os("VICTORY_PAD_FOCUS").is_some_and(|v| v == "1"))
    }

    /// The foreground window is one of ours (the title's or our fallback).
    fn focused() -> bool {
        let mut process = 0;
        // SAFETY: plain queries; a null window gives process 0.
        unsafe {
            GetWindowThreadProcessId(GetForegroundWindow(), &mut process);
            process == GetCurrentProcessId()
        }
    }

    #[test]
    fn a_keys_file_holds_each_key_for_its_seconds() {
        let now = Instant::now();
        let asked = asked("Enter 0.2\nJ 1.5\nnot a key 3\nW -1\nX\n", now);
        assert_eq!(
            asked,
            [
                (now + Duration::from_millis(200), 0x0D),
                (now + Duration::from_millis(1500), b'J')
            ]
        );
    }

    #[test]
    fn a_batch_written_after_the_file_is_taken_waits_for_the_next_look() {
        let dir = tempfile::tempdir().unwrap();
        let (file, taken) = (
            dir.path().join("keys.txt"),
            dir.path().join("keys.txt.taken"),
        );
        assert_eq!(take(&file, &taken), None);
        std::fs::write(&file, "Enter 0.3\n").unwrap();
        assert_eq!(take(&file, &taken).as_deref(), Some("Enter 0.3\n"));
        assert!(!file.exists() && !taken.exists());
        // the script's next batch, after the take: still there, and the next look's
        std::fs::write(&file, "L 1.5\n").unwrap();
        assert!(file.exists());
        assert_eq!(take(&file, &taken).as_deref(), Some("L 1.5\n"));
    }

    #[test]
    fn host_pads_convert_to_console_pads() {
        let pad = XINPUT_GAMEPAD {
            wButtons: XINPUT_GAMEPAD_A | XINPUT_GAMEPAD_START | XINPUT_GAMEPAD_DPAD_LEFT,
            bLeftTrigger: 255,
            sThumbLX: -32768,
            sThumbLY: 32767,
            ..Default::default()
        };
        let state = convert(&pad);
        assert_eq!(state.buttons, A | MENU | LEFT);
        assert_eq!(
            (
                state.left_trigger,
                state.left_x,
                state.left_y,
                state.right_x
            ),
            (1.0, -1.0, 1.0, 0.0)
        );
    }

    /// Hardware probe, not a check: prints what each host slot holds
    /// whenever that changes, for `VICTORY_PROBE_SECS` (default 60), so a
    /// pad can be unplugged, switched to Bluetooth or put behind a remapper
    /// while it runs. `cargo test -p victory-hle probe_host_pads -- --ignored --nocapture`
    #[test]
    #[ignore = "needs real pads and someone to plug them"]
    fn probe_host_pads() {
        let secs = std::env::var("VICTORY_PROBE_SECS")
            .ok()
            .and_then(|s| s.parse().ok())
            .unwrap_or(60);
        let end = Instant::now() + Duration::from_secs(secs);
        let mut host = Host::default();
        let mut last = String::new();
        let start = Instant::now();
        while Instant::now() < end {
            let mut line = String::new();
            for slot in 0..PADS {
                let xinput = host.xinput(slot).is_some();
                let pad = host.pad(slot);
                let from = match (pad, xinput) {
                    (None, _) => "-",
                    (Some(_), true) => "xinput",
                    (Some(_), false) => "hid",
                };
                let pressed = pad.map(|p| p.buttons).unwrap_or(0);
                line += &format!("[{slot}: {from} {pressed:#06x}] ");
            }
            line += &format!("hid pads: {}", super::dualsense::pads().len());
            if line != last {
                println!("{:6.1}s {line}", start.elapsed().as_secs_f32());
                last = line;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::HleResolver;
    use crate::HostPolicy;
    use victory_loader::Provenance;
    use victory_pe::ImportSymbol;

    #[derive(Default)]
    struct FakeHost {
        pads: [Option<PadState>; PADS],
        keys: Vec<KeyState>,
        mouse: Mouse,
        rumble: Vec<(usize, u16, u16)>,
    }

    struct Fake(Arc<Mutex<FakeHost>>);

    impl Source for Fake {
        fn pad(&mut self, slot: usize) -> Option<PadState> {
            self.0.lock().unwrap().pads[slot]
        }
        fn keys(&mut self) -> Vec<KeyState> {
            self.0.lock().unwrap().keys.clone()
        }
        fn mouse(&mut self, _: u64, wanted: bool, _: Duration) -> Mouse {
            if wanted {
                self.0.lock().unwrap().mouse.clone()
            } else {
                Mouse::default()
            }
        }
        fn rumble(&mut self, slot: usize, low: u16, high: u16) {
            self.0.lock().unwrap().rumble.push((slot, low, high));
        }
    }

    fn fake() -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        fake_with(false)
    }

    fn fake_with(one_pad: bool) -> (&'static Hub, Arc<Mutex<FakeHost>>) {
        let host = Arc::new(Mutex::new(FakeHost::default()));
        let hub = Hub::new(Box::new(Fake(Arc::clone(&host))), one_pad);
        hub.poll();
        (hub, host)
    }

    fn key(virtual_key: u8) -> KeyState {
        KeyState {
            scan_code: u32::from(virtual_key) + 0x100,
            virtual_key,
            ..Default::default()
        }
    }

    fn slot<F: Copy, T>(object: *const T, offset: usize) -> F {
        // SAFETY: our objects start with their table, which has the slot.
        let f = unsafe { *(*(object as *const *const *const ())).add(offset / 8) };
        // SAFETY: the caller names the slot's signature.
        unsafe { std::mem::transmute_copy(&f) }
    }

    /// Device callbacks seen: device index, current and previous status.
    type Log = Mutex<Vec<(usize, u32, u32)>>;

    extern "system" fn record(
        _token: u64,
        context: *mut c_void,
        device: *const Device,
        _timestamp: u64,
        current: u32,
        previous: u32,
    ) {
        // SAFETY: the test passes its log and one of the hub's devices.
        let (log, index) = unsafe { (&*(context as *const Log), (*device).index) };
        log.lock().unwrap().push((index, current, previous));
    }

    fn register(hub: &Hub, kind: u32, enumeration: u32, log: &Log) -> u64 {
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let mut token = 0;
        let context = log as *const Log as *mut c_void;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let hr = register(
            &hub.object,
            std::ptr::null(),
            kind,
            1,
            enumeration,
            context,
            Some(record),
            &mut token,
        );
        assert_eq!(hr, S_OK);
        assert_ne!(token, 0);
        token
    }

    fn result(hr: HRESULT, out: *const c_void) -> Result<*const Reading, HRESULT> {
        if hr == S_OK {
            Ok(out.cast())
        } else {
            assert!(out.is_null());
            Err(hr)
        }
    }

    fn current(hub: &Hub, kind: u32, device: usize) -> Result<*const Reading, HRESULT> {
        type Current = extern "system" fn(This, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let hr = slot::<Current, _>(&hub.object, 0x20)(
            &hub.object,
            kind,
            &hub.devices[device],
            &mut out,
        );
        result(hr, out)
    }

    fn walk(hub: &Hub, offset: usize, from: *const Reading) -> Result<*const Reading, HRESULT> {
        type Walk = extern "system" fn(This, *const Reading, u32, *const Device, Out) -> HRESULT;
        let mut out = std::ptr::null();
        let device = reading(from).device;
        let hr =
            slot::<Walk, _>(&hub.object, offset)(&hub.object, from, GAMEPAD_KIND, device, &mut out);
        result(hr, out)
    }

    fn pad(reading: *const Reading) -> PadState {
        let mut state = PadState::default();
        let get =
            slot::<extern "system" fn(*const Reading, *mut PadState) -> bool, _>(reading, 0xb0);
        assert!(get(reading, &mut state));
        state
    }

    fn stamp(reading: *const Reading) -> (u64, u64) {
        let time = slot::<extern "system" fn(*const Reading) -> u64, _>(reading, 0x28);
        let sequence = slot::<extern "system" fn(*const Reading, u32) -> u64, _>(reading, 0x20);
        (time(reading), sequence(reading, GAMEPAD_KIND))
    }

    fn release(reading: *const Reading) {
        slot::<extern "system" fn(*const Reading) -> u32, _>(reading, 0x10)(reading);
    }

    #[test]
    fn ordinal_one_resolves_to_create() {
        let r = HleResolver::new(HostPolicy::none());
        assert_eq!(
            r.classify("GameInput.dll", &ImportSymbol::Ordinal(1)),
            Some(Provenance::Hle)
        );
        assert_eq!(r.classify("GameInput.dll", &ImportSymbol::Ordinal(2)), None);
    }

    #[test]
    fn pads_connect_report_and_disconnect() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        // Blocking enumeration ran before registration returned: with no
        // host pad the keyboard's stand-in is the only one.
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);
        // Connected and input enabled only: more bits read as a lost controller (Vertex b1952f92).
        assert_eq!(device_status(&hub.devices[FALLBACK]), STATUS_CONNECTED);
        assert_eq!(device_status(&hub.devices[KEYBOARD]), STATUS_CONNECTED);

        host.lock().unwrap().pads[1] = Some(PadState {
            buttons: A,
            left_x: 0.5,
            ..Default::default()
        });
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[1..],
            [(1, STATUS_CONNECTED, 0), (FALLBACK, 0, STATUS_CONNECTED)]
        );

        let first = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(first).buttons, A);
        assert_eq!(pad(first).left_x, 0.5);
        // No change, no new reading.
        hub.poll();
        let again = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(again, first);
        release(again);

        std::thread::sleep(Duration::from_millis(2));
        host.lock().unwrap().pads[1].as_mut().unwrap().buttons = B;
        hub.poll();
        let second = current(hub, GAMEPAD_KIND, 1).unwrap();
        assert_eq!(pad(second).buttons, B);
        let (t1, s1) = stamp(first);
        let (t2, s2) = stamp(second);
        assert!(t2 > t1 && s2 == s1 + 1);
        assert!(t2 <= now());

        // The title's edge check: previous of current, and back again.
        assert_eq!(walk(hub, 0x30, second), Ok(first));
        assert_eq!(walk(hub, 0x28, first), Ok(second));
        assert_eq!(walk(hub, 0x28, second), Err(READING_NOT_FOUND));
        assert_eq!(walk(hub, 0x30, first), Err(READING_NOT_FOUND));
        for r in [first, first, second, second] {
            release(r);
        }

        host.lock().unwrap().pads[1] = None;
        hub.poll();
        assert_eq!(
            log.lock().unwrap()[3..],
            [(1, 0, STATUS_CONNECTED), (FALLBACK, STATUS_CONNECTED, 0)]
        );
        assert_eq!(current(hub, GAMEPAD_KIND, 1), Err(DEVICE_DISCONNECTED));
        // The stand-in is back, at rest.
        let rest = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        assert_eq!(pad(rest), PadState::default());
        release(rest);
    }

    #[test]
    fn keys_feed_the_keyboard_and_the_stand_in_pad() {
        let (hub, host) = fake();
        let log = Log::default();
        register(hub, KEYBOARD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(KEYBOARD, STATUS_CONNECTED, 0)]);

        let keys = vec![key(b'W'), key(0x0D), key(b'L'), key(b'O')];
        host.lock().unwrap().keys = keys.clone();
        hub.poll();
        let r = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        let count = slot::<extern "system" fn(*const Reading) -> u32, _>(r, 0x70);
        let state =
            slot::<extern "system" fn(*const Reading, u32, *mut KeyState) -> u32, _>(r, 0x78);
        assert_eq!(count(r), 4);
        let mut got = [KeyState::default(); 8];
        assert_eq!(state(r, 8, got.as_mut_ptr()), 4);
        assert_eq!(got[..4], keys[..]);
        release(r);

        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        let mut state = pad(r);
        assert_eq!(
            state,
            PadState {
                buttons: A,
                left_y: 1.0,
                right_x: 1.0,
                right_trigger: 1.0,
                ..Default::default()
            }
        );
        release(r);
        // A keyboard reading is no gamepad reading.
        assert_eq!(current(hub, GAMEPAD_KIND, KEYBOARD), Err(READING_NOT_FOUND));
        let r = current(hub, KEYBOARD_KIND, KEYBOARD).unwrap();
        let get = slot::<extern "system" fn(*const Reading, *mut PadState) -> bool, _>(r, 0xb0);
        assert!(!get(r, &mut state));
        assert_eq!(state, PadState::default());
        release(r);
    }

    /// The stand-in pad's state as the title reads it.
    fn look(hub: &Hub) -> PadState {
        let r = current(hub, GAMEPAD_KIND, FALLBACK).unwrap();
        let state = pad(r);
        release(r);
        state
    }

    #[test]
    fn every_pad_control_has_a_key_or_the_mouse() {
        let walk = binds::Binds::read(binds::DEFAULT).0.walk;
        let press = |vk: u8| fallback(&[key(vk)], &Mouse::default(), &walk);
        let click = |vk: u8| {
            let mouse = Mouse {
                buttons: vec![vk],
                ..Default::default()
            };
            fallback(&[], &mouse, &walk)
        };
        // The buttons, each from the keyboard alone.
        let all: [(u32, &[u8]); 14] = [
            (MENU, &[0x1B, b'P']),
            (VIEW, b"V"),
            (A, &[0x0D, 0xA0]),
            (B, &[0x08, b'R']),
            (X, b" X"),
            (Y, b"FY"),
            (UP, &[0x26, b'1']),
            (DOWN, &[0x28, b'2']),
            (LEFT, &[0x25, b'3']),
            (RIGHT, &[0x27, b'4', b'E']),
            (LEFT_SHOULDER, &[TAB]),
            (RIGHT_SHOULDER, b"Q"),
            (LEFT_STICK, &[0xA2, b'Z']),
            (RIGHT_STICK, b"CH"),
        ];
        for (button, keys) in all {
            for &vk in keys {
                let want = PadState {
                    buttons: button,
                    ..Default::default()
                };
                assert_eq!(press(vk), want, "key {vk:#x}");
            }
        }
        assert_eq!(all.iter().fold(0, |bits, (b, _)| bits | b), 0x3FFF);
        // Aim and fire, by mouse and by keyboard.
        let trigger = |s: PadState| (s.left_trigger, s.right_trigger, s.buttons);
        for state in [click(mouse::RIGHT), press(b'U')] {
            assert_eq!(trigger(state), (1.0, 0.0, 0));
        }
        for state in [click(mouse::LEFT), press(b'O')] {
            assert_eq!(trigger(state), (0.0, 1.0, 0));
        }
        assert_eq!(click(mouse::MIDDLE).buttons, RIGHT_STICK);
        assert_eq!(click(mouse::BACK).buttons, LEFT_SHOULDER);
        assert_eq!(click(mouse::FORWARD).buttons, RIGHT_SHOULDER);
        // Both directions of every stick axis.
        let left = |vk| (press(vk).left_x, press(vk).left_y);
        assert_eq!([left(b'W'), left(b'S')], [(0.0, 1.0), (0.0, -1.0)]);
        assert_eq!([left(b'D'), left(b'A')], [(1.0, 0.0), (-1.0, 0.0)]);
        let right = |vk| (press(vk).right_x, press(vk).right_y);
        assert_eq!([right(b'I'), right(b'K')], [(0.0, 1.0), (0.0, -1.0)]);
        assert_eq!([right(b'L'), right(b'J')], [(1.0, 0.0), (-1.0, 0.0)]);
        let turned = Mouse {
            stick: (0.5, -0.75),
            ..Default::default()
        };
        let state = fallback(&[], &turned, &walk);
        assert_eq!((state.right_x, state.right_y), (0.5, -0.75));
        // Alt+Tab leaves the title alone.
        let switching = [key(mouse::RELEASE), key(TAB)];
        assert_eq!(fallback(&switching, &Mouse::default(), &walk), PadState::default());
    }

    #[test]
    fn esc_gives_the_mouse_back_and_still_presses_menu() {
        let esc = |vk: u8| vk == mouse::ESC;
        assert!(mouse::letting_go(esc));
        // With the mouse given back (no buttons, no motion), the key alone
        // is the pad's Menu, as keys.txt binds it.
        let walk = binds::Binds::read(binds::DEFAULT).0.walk;
        let state = fallback(&[key(mouse::ESC)], &Mouse::default(), &walk);
        assert_eq!(state.buttons, MENU);
        let (hub, host) = fake();
        host.lock().unwrap().keys = vec![key(mouse::ESC)];
        hub.poll();
        assert_eq!(look(hub).buttons, MENU);
    }

    #[test]
    fn the_mouse_reaches_the_stand_in_pad_and_not_a_connected_one() {
        let (hub, host) = fake();
        host.lock().unwrap().mouse = Mouse {
            buttons: vec![mouse::LEFT, mouse::RIGHT],
            stick: (0.5, -0.5),
            ..Default::default()
        };
        hub.poll();
        let want = PadState {
            left_trigger: 1.0,
            right_trigger: 1.0,
            right_x: 0.5,
            right_y: -0.5,
            ..Default::default()
        };
        assert_eq!(look(hub), want);
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        let r = current(hub, GAMEPAD_KIND, 0).unwrap();
        assert_eq!(pad(r), PadState::default());
        release(r);
    }

    #[test]
    fn a_tap_between_two_looks_is_seen_once() {
        let (hub, host) = fake();
        assert_eq!(look(hub), PadState::default());
        host.lock().unwrap().mouse.buttons = vec![mouse::LEFT];
        host.lock().unwrap().keys = vec![key(b'R')];
        hub.poll();
        host.lock().unwrap().mouse.buttons.clear();
        host.lock().unwrap().keys.clear();
        hub.poll();
        hub.poll();
        let state = look(hub);
        assert_eq!((state.right_trigger, state.buttons), (1.0, B));
        hub.poll();
        assert_eq!(look(hub), PadState::default());
        // A title that does not look gets no old presses.
        let mut unseen = Unseen::default();
        let pressed = PadState {
            buttons: A,
            ..Default::default()
        };
        assert_eq!(unseen.add(pressed, 1_000), pressed);
        assert_eq!(unseen.add(PadState::default(), 2_000), pressed);
        let late = 2_000 + Unseen::LONGEST;
        assert_eq!(unseen.add(PadState::default(), late), PadState::default());
    }

    #[test]
    fn a_host_pad_feeds_the_one_pad_which_never_goes() {
        let (hub, host) = fake_with(true);
        let log = Log::default();
        register(hub, GAMEPAD_KIND, 2, &log);
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);
        let pad = |hub: &Hub| match &hub.state().slots[FALLBACK].history.back().unwrap().value {
            Value::Pad(p) => *p,
            Value::Keys(_) => unreachable!(),
        };
        host.lock().unwrap().keys = vec![key(b'D')];
        hub.poll();
        assert_eq!(pad(hub).left_x, 1.0);
        // A pad is switched on, in any slot: its input arrives, beside the
        // keyboard's, and no device comes or goes.
        host.lock().unwrap().pads[2] = Some(PadState {
            buttons: A,
            left_y: -0.5,
            ..Default::default()
        });
        hub.poll();
        let p = pad(hub);
        assert_eq!((p.buttons, p.left_x, p.left_y), (A, 1.0, -0.5));
        let device: *const Device = &hub.devices[FALLBACK];
        set_rumble(device, &[1.0, 0.0, 0.0, 0.0]);
        assert_eq!(host.lock().unwrap().rumble, [(2, u16::MAX, 0)]);
        // And off again.
        host.lock().unwrap().pads[2] = None;
        host.lock().unwrap().keys.clear();
        hub.poll();
        assert_eq!(pad(hub), PadState::default());
        assert_eq!(log.lock().unwrap().len(), 1);
        assert!(!hub.state().slots[2].connected);
    }

    #[test]
    fn async_enumeration_waits_for_the_poll_and_unregistering_stops_callbacks() {
        let (hub, host) = fake();
        let log = Log::default();
        let token = register(hub, GAMEPAD_KIND, ASYNC_ENUMERATION, &log);
        assert!(log.lock().unwrap().is_empty());
        hub.poll();
        assert_eq!(*log.lock().unwrap(), [(FALLBACK, STATUS_CONNECTED, 0)]);

        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(unregister(&hub.object, token, 5000));
        host.lock().unwrap().pads[0] = Some(PadState::default());
        hub.poll();
        assert_eq!(log.lock().unwrap().len(), 1);
    }

    #[test]
    fn unregistering_waits_for_a_running_callback() {
        use std::sync::atomic::AtomicBool;
        static INSIDE: AtomicBool = AtomicBool::new(false);
        static LEAVE: AtomicBool = AtomicBool::new(false);
        static FROM_INSIDE: AtomicU32 = AtomicU32::new(0);
        extern "system" fn slow(
            token: u64,
            context: *mut c_void,
            _: *const Device,
            _: u64,
            _: u32,
            _: u32,
        ) {
            // From inside its own callback, unregistering fails at once.
            let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(context, 0x68);
            if !unregister(context.cast(), token, 0) {
                FROM_INSIDE.fetch_add(1, Ordering::SeqCst);
            }
            INSIDE.store(true, Ordering::SeqCst);
            while !LEAVE.load(Ordering::SeqCst) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        let (hub, host) = fake();
        type Register = extern "system" fn(
            This,
            *const Device,
            u32,
            u32,
            u32,
            *mut c_void,
            Option<DeviceCallback>,
            *mut u64,
        ) -> HRESULT;
        let register = slot::<Register, _>(&hub.object, 0x48);
        let mut token = 0;
        let context = (&raw const hub.object).cast_mut().cast();
        assert_eq!(
            register(
                &hub.object,
                std::ptr::null(),
                GAMEPAD_KIND,
                1,
                0,
                context,
                Some(slow),
                &mut token
            ),
            S_OK
        );
        host.lock().unwrap().pads[1] = Some(PadState::default());
        let poller = std::thread::spawn(|| hub.poll());
        while !INSIDE.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(1));
        }
        let unregister = slot::<extern "system" fn(This, u64, u64) -> bool, _>(&hub.object, 0x68);
        assert!(
            !unregister(&hub.object, token, 5000),
            "times out while it runs"
        );
        let leave = std::thread::spawn(|| {
            std::thread::sleep(Duration::from_millis(50));
            LEAVE.store(true, Ordering::SeqCst);
        });
        let start = Instant::now();
        assert!(unregister(&hub.object, token, u64::MAX), "waits for it");
        assert!(start.elapsed() >= Duration::from_millis(40));
        assert_eq!(FROM_INSIDE.load(Ordering::SeqCst), 1);
        poller.join().unwrap();
        leave.join().unwrap();
    }

    #[test]
    fn devices_are_found_by_id_and_rumble_reaches_the_host() {
        let (hub, host) = fake();
        host.lock().unwrap().pads[2] = Some(PadState::default());
        hub.poll();
        let device = &hub.devices[2] as *const Device;
        let info = slot::<extern "system" fn(*const Device) -> *const u8, _>(device, 0x18);
        // SAFETY: the info has the id at +0x20.
        let id = unsafe { *(info(device).add(0x20) as *const [u8; 32]) };
        assert_ne!(id, [0; 32]);

        type Find = extern "system" fn(This, *const [u8; 32], Out) -> HRESULT;
        let find = slot::<Find, _>(&hub.object, 0x80);
        let mut out = std::ptr::null();
        assert_eq!(find(&hub.object, &id, &mut out), S_OK);
        assert_eq!(out, device.cast());
        assert_eq!(find(&hub.object, &[1; 32], &mut out), DEVICE_NOT_FOUND);
        assert!(out.is_null());

        type Rumble = extern "system" fn(*const Device, *const [f32; 4]);
        let rumble = slot::<Rumble, _>(device, 0x50);
        rumble(device, &[0.5, 1.0, 1.0, 1.0]);
        rumble(&hub.devices[FALLBACK], &[1.0; 4]);
        rumble(device, std::ptr::null());
        assert_eq!(host.lock().unwrap().rumble, [(2, 32767, 65535), (2, 0, 0)]);
    }
}

#[cfg(test)]
mod latch_tests {
    use super::*;

    /// A tap that ends before the title looks is still reported, until the
    /// title has looked [`LATCH_LOOKS`] times.
    #[test]
    fn a_tap_between_two_looks_is_kept_until_the_title_has_looked() {
        let mut latch = Latch::default();
        let t = Instant::now();
        // Down at look 10, up 8 ms later with the title not having looked.
        assert_eq!(latch.report(&[27], 10, t), [27]);
        assert_eq!(latch.report(&[], 10, t + POLL), [27]);
        // One look: still down (a second reading of the same frame may follow).
        assert_eq!(latch.report(&[], 11, t + POLL * 2), [27]);
        // Two looks: released.
        assert!(latch.report(&[], 12, t + POLL * 3).is_empty());
    }

    /// A held key stays down however often the title looks, and is released
    /// as soon as it is let go once the title has seen it.
    #[test]
    fn a_held_key_is_down_while_held_and_no_longer() {
        let mut latch = Latch::default();
        let t = Instant::now();
        assert_eq!(latch.report(&[65], 0, t), [65]);
        assert_eq!(latch.report(&[65], 50, t + Duration::from_secs(5)), [65]);
        assert!(latch.report(&[], 50, t + Duration::from_secs(5) + POLL).is_empty());
    }

    /// With a title that does not look, a tap is not held for ever.
    #[test]
    fn a_tap_is_dropped_after_a_while_without_looks() {
        let mut latch = Latch::default();
        let t = Instant::now();
        assert_eq!(latch.report(&[13], 3, t), [13]);
        assert_eq!(latch.report(&[], 3, t + LATCH_MAX / 2), [13]);
        assert!(latch.report(&[], 3, t + LATCH_MAX + POLL).is_empty());
    }

    /// Presses are kept apart: one tap ending does not end another key's hold.
    #[test]
    fn keys_are_latched_one_by_one() {
        let mut latch = Latch::default();
        let t = Instant::now();
        assert_eq!(latch.report(&[1, 2], 0, t), [1, 2]);
        assert_eq!(latch.report(&[2], 2, t + POLL), [2]);
    }
}
