//! The F1 settings menu, from Dolores (git.gtahub.st/Trex/Dolores, op-lite
//! c9cf41a2 and 4f4063e2: GRAPHICS > ASPECT RATIO, HUD SIZE).
//! `VICTORY_MENU=0` leaves it out (no key thread). F1 shows and hides it while our window has F1 shows and hides it while our window has
//! the focus; Up/Down pick a setting, Enter opens a folder or runs the line
//! picked, Left/Right change it, Esc goes back a folder (Esc on the first page
//! closes), Backspace goes back too. While it is shown the title sees no
//! keyboard or mouse (`crate::SETTINGS_MENU_OPEN`, read by the input module);
//! a pad still works.
//!
//! The settings are read once at start, so a change is saved at once to
//! `victory-settings.txt` beside `victory.toml` (`VICTORY_MENU_FILE`, which
//! `victory_core::Config::load` defaults to that file and applies over the
//! toml's `[env]` at every start) and takes effect at the next start; a
//! variable set before the start still wins. The few settings that are read
//! at each use change at once (`LIVE`).
//!
//! In every build. Drawn as the stats panel is: the box composed in colour
//! and copied onto the swap chain's buffer, in the middle of the picture,
//! with the game showing past its rounded corners.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, VK_BACK, VK_DOWN, VK_ESCAPE, VK_F1, VK_LEFT, VK_RETURN, VK_RIGHT, VK_UP,
};
use windows_sys::Win32::UI::Input::XboxController::{
    XINPUT_GAMEPAD_A, XINPUT_GAMEPAD_B, XINPUT_GAMEPAD_DPAD_DOWN, XINPUT_GAMEPAD_DPAD_LEFT,
    XINPUT_GAMEPAD_DPAD_RIGHT, XINPUT_GAMEPAD_DPAD_UP, XINPUT_GAMEPAD_LEFT_SHOULDER,
    XINPUT_GAMEPAD_RIGHT_SHOULDER, XINPUT_GAMEPAD_START, XINPUT_GAMEPAD_Y, XINPUT_STATE,
    XInputGetState,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

use super::font::{colours, glyph};
use super::{Host, HostList, transition};

const GLYPH: (u32, u32) = (5, 7);
const CELL: (u32, u32) = (6, 9);
const COLUMNS: u32 = 60;
/// Lines of the box: a title, a help line, a blank, the lines shown, a
/// blank, what the line picked does (`ABOUT`, else blank), a note and the
/// repository's link.
const ROWS: usize = 12;
const LINES: u32 = ROWS as u32 + 9;
/// (Dolores) The reset action, shown amber.
const RESET: usize = 1;
/// (Dolores) The CLOSE action, shown quiet.
const CLOSE: usize = 2;
const ABOUT_RESET: [&str; 3] = [
    "DELETES THE SAVED SETTINGS FILE: THE LAUNCHER AND",
    "VICTORY.TOML SETTINGS APPLY AT THE NEXT START.",
    "IT DOES NOT DELETE ANYTHING ELSE.",
];
/// The last line of the box: where this build comes from.
const REPO: &str = "MENU: GIT.GTAHUB.ST/TREX/DOLORES   BUILD: LEGENDARY";
/// The pad's chords, as key codes of their own (the key thread pushes them
/// beside the keyboard's): a TV's Punktfunk client sends the pad, not F1/F7.
const VK_PERF_PAGE: u16 = 0xE000;
const VK_FG_TOGGLE: u16 = 0xE001;
const VK_PRESET_PREV: u16 = 0xE002;
const VK_PRESET_NEXT: u16 = 0xE003;
/// The Performance folder's index in [`FOLDERS`].
const PERFORMANCE: usize = 1;
const RIM: u32 = 4;
const UPLOADS: usize = 4;

/// A setting: the variable, its name in the menu, the values it takes
/// (`""`: not set, the build's own default), and whether a change applies at once.
struct Item {
    var: &'static str,
    label: &'static str,
    values: &'static [(&'static str, &'static str)],
    live: bool,
}


/// The first value of each is the build's own default.
#[rustfmt::skip]
const ITEMS: &[Item] = &[
    // The output's shape at its line count (Series X; turns the output size patch on,
    // apps/victory `native_size`).
    Item { var: "VICTORY_ASPECT", label: "ASPECT RATIO", values: &[("16:9", "16:9"), ("21:9", "21:9"), ("4:3", "4:3")], live: false },
    // (Dolores) The output's lines: the HUD is laid out for 2160, so fewer draw it larger
    // (21:9 stops at 1856 lines, 4K's pixels). More lines cost the card more.
    Item { var: "VICTORY_HUD_LINES", label: "HUD SIZE", values: &[("1440", "LARGE (1440 LINES)"), ("2160", "NORMAL (2160 LINES)")], live: false },
    // The statistics panel (`host/panel.rs`): the pad's LB+RB+Back does the same.
    Item { var: "VICTORY_PANEL", label: "STATISTICS PANEL", values: &[("", "AS PLAYED"), ("1", "FULL"), ("compact", "COMPACT"), ("0", "HIDDEN")], live: true },
    // The same switch F7 toggles (`framegen.rs`): the pad's LB+RB+Y.
    Item { var: "VICTORY_FRAMEGEN_PAUSED", label: "FRAME GENERATION", values: &[("0", "ON"), ("1", "PAUSED")], live: true },
    // Our frame clock (`victory-gpu`'s `frame`): a raw cap for every frame,
    // so frame generation has a steady base to double (50 ms: 20 -> 40).
    Item { var: "VICTORY_FRAME_INTERVAL_MS", label: "FRAME CAP", values: &[("", "TITLE'S OWN"), ("50", "20 FPS (STABLE 40 FG)"), ("33.333", "30 FPS"), ("16.667", "60 FPS")], live: false },
    // FidelityFX's sharpening (`victory-hle`'s `fidelityfx`): the title's own
    // when unset; higher is sharper and rings more.
    Item { var: "VICTORY_FFX_SHARPEN", label: "FSR SHARPNESS", values: &[("", "TITLE'S OWN"), ("0.5", "0.5"), ("0.8", "0.8 (SHARP)"), ("1.0", "1.0 (MAX)"), ("off", "OFF")], live: false },
    // A bundle of the rows below, chosen at once: the pad's LB+RB+D-pad.
    Item { var: "VICTORY_PERF_PRESET", label: "PERFORMANCE PRESET", values: &[("quality", "QUALITY"), ("balanced", "BALANCED"), ("performance", "PERFORMANCE")], live: false },
    // The submission relay's depth (`host.rs late_most`): read at each
    // submission, so the menu applies it at once.
    Item { var: "VICTORY_LATE_MOST", label: "LATES IN FLIGHT", values: &[("512", "512"), ("384", "384 (CLANKER)"), ("256", "256 (BUILD DEFAULT)")], live: true },
    // Presents in the line (`queue/behind.rs`): 2 overlaps the next frame's
    // record with this present; the FG order was measured at 1.
    Item { var: "VICTORY_FRAMES_MOST", label: "PRESENTS IN FLIGHT", values: &[("1", "1"), ("2", "2 (PIPELINE)"), ("3", "3"), ("4", "4")], live: true },
    // The sweep interval (`host.rs sweep_every_ms`): rarer keeps the card's
    // staging and textures longer; the pressed interval applies under pressure.
    Item { var: "VICTORY_SWEEP_EVERY_MS", label: "SWEEP WHEN IDLE (MS)", values: &[("15000", "15000 (DEFAULT)"), ("8000", "8000"), ("5000", "5000"), ("1000", "1000 (OLD)")], live: true },
    Item { var: "VICTORY_SWEEP_PRESSED_MS", label: "SWEEP WHEN FULL (MS)", values: &[("1500", "1500 (DEFAULT)"), ("8000", "8000")], live: true },
    // What a slot keeps showing while a new texture is made (foxhound 2f1fb79).
    Item { var: "VICTORY_KEEP_SHOWN", label: "KEEP LAST TEXTURE", values: &[("1", "1 (SAME KIND)"), ("2", "2 (ANY SAME SIZE)"), ("0", "0 (NONE)")], live: true },
    // The title's traced indirect light: the structure builder makes its rays
    // hit the world (off-screen lights included); the card's node test runs
    // the intersections on the ray accelerators.
    Item { var: "VICTORY_BVH_BUILDER", label: "RAY-TRACED GLOBAL GI", values: &[("", "AS LAUNCHED"), ("1", "ON (BUILDER)"), ("0", "OFF (AMBIENT STAND-IN)")], live: false },
    Item { var: "VICTORY_BVH_HARDWARE", label: "HARDWARE RAY TESTS", values: &[("", "AS LAUNCHED"), ("1", "ON (RDNA RAY UNITS)"), ("0", "OFF (INLINE)")], live: false },
    // The stand-in's share of the screen-space estimate, when the builder is off.
    Item { var: "VICTORY_AMBIENT", label: "AMBIENT ESTIMATE", values: &[("0.8", "0.8 (DEFAULT)"), ("1.0", "1.0"), ("0.5", "0.5"), ("0", "OFF (TITLE'S OWN)")], live: true },
    Item { var: "VICTORY_AMBIENT_RT", label: "KEEP TRACED LIGHT", values: &[("", "AS LAUNCHED"), ("0", "OFF (NO BAND)"), ("0.7,1.5", "BAND 0.7-1.5")], live: true },
    // The title's LOD and cull settings (`loader/detail.rs`, xmem df5e808):
    // read once at start, and kept at the value asked for.
    Item { var: "VICTORY_LOD_SCALE", label: "WORLD LOD SCALE", values: &[("1.0", "1.0 (TITLE)"), ("0.5", "0.5"), ("0.35", "0.35 (HYDRA)"), ("0.25", "0.25"), ("0.1", "0.1")], live: false },
    Item { var: "VICTORY_SMALL_CULL", label: "SMALL-OBJECT CULL", values: &[("1.0", "1.0 (TITLE)"), ("2.5", "2.5"), ("3.5", "3.5"), ("5.0", "5.0"), ("8.0", "8.0")], live: false },
    Item { var: "VICTORY_VEHICLE_LOD_BIAS", label: "VEHICLE LOD BIAS", values: &[("0.0", "0.0 (TITLE)"), ("0.5", "0.5"), ("1.5", "1.5"), ("2.0", "2.0")], live: false },
    // The furthest-reaching RAGE 9 shadow/foliage/volumetric switches (xmem
    // 95966c7). Lower shadow quality and fewer cascades can make a low sun's
    // long tree shadows shimmer more; higher is the quality direction.
    Item { var: "VICTORY_GRASS_SHADOWS", label: "GRASS SHADOWS", values: &[("", "TITLE'S OWN"), ("0", "OFF")], live: false },
    Item { var: "VICTORY_SHADOW_EXTRAS", label: "ALPHA/PARTICLE SHADOWS", values: &[("", "TITLE'S OWN"), ("0", "OFF")], live: false },
    Item { var: "VICTORY_LOW_SHADOWS", label: "SHADOW RESOLUTION", values: &[("", "TITLE'S OWN"), ("2048", "2048"), ("1536", "1536"), ("1280", "1280"), ("1024", "1024"), ("768", "768"), ("512", "512")], live: false },
    Item { var: "VICTORY_SHADOW_CASCADES", label: "SHADOW CASCADES", values: &[("", "TITLE'S OWN (4)"), ("1", "1"), ("2", "2"), ("3", "3")], live: false },
    Item { var: "VICTORY_SHADOW_DIST", label: "SHADOW DISTANCE", values: &[("", "TITLE'S OWN"), ("low", "LOW (NO LONG SHADOWS)")], live: false },
    Item { var: "VICTORY_TREE_TESS", label: "TREE TESSELLATION", values: &[("", "TITLE'S OWN"), ("0", "OFF")], live: false },
    Item { var: "VICTORY_FOLIAGE_TIER", label: "FOLIAGE DISTANCE", values: &[("", "TITLE'S OWN"), ("low", "LOW")], live: false },
    Item { var: "VICTORY_LOW_VOLUMETRIC", label: "VOLUMETRIC MAP", values: &[("", "TITLE'S OWN"), ("1", "LOW (128PX)")], live: false },
    Item { var: "VICTORY_VOLUMETRIC_QUALITY", label: "VOLUMETRIC QUALITY", values: &[("", "TITLE'S OWN"), ("0", "0 LOW"), ("1", "1 MED"), ("2", "2 HIGH"), ("3", "3 ULTRA")], live: false },
    Item { var: "VICTORY_TREE_QUALITY", label: "TREE QUALITY", values: &[("", "TITLE'S OWN"), ("0", "0 LOW"), ("1", "1 MED"), ("2", "2 HIGH"), ("3", "3 ULTRA")], live: false },
    Item { var: "VICTORY_WORLD_DIST_SCALE", label: "WORLD DISTANCE", values: &[("", "TITLE'S OWN"), ("0.8", "0.8"), ("0.6", "0.6")], live: false },
    Item { var: "VICTORY_TESS_LOW", label: "TESSELLATION QUALITY", values: &[("", "TITLE'S OWN"), ("1", "LOW")], live: false },
    Item { var: "VICTORY_ITER_TIER", label: "SUBSYSTEM ITERATIONS", values: &[("", "TITLE'S OWN"), ("0", "LOW")], live: false },
];
/// The lines after the folders.
const ACTIONS: [&str; 3] = ["SAVE FOR NEXT START", "RESET ALL TO PLAY DEFAULTS", "CLOSE"];

/// (Dolores) The menu's folders: a name and its settings by variable, in the
/// order shown. The last folder (an empty list) takes every setting no other
/// folder names.
const FOLDERS: [(&str, &[&str]); 4] = [
    ("GRAPHICS", &["VICTORY_ASPECT", "VICTORY_HUD_LINES"]),
    (
        "PERFORMANCE",
        &[
            "VICTORY_PERF_PRESET",
            "VICTORY_PANEL",
            "VICTORY_FRAMEGEN_PAUSED",
            "VICTORY_LATE_MOST",
            "VICTORY_FRAMES_MOST",
        ],
    ),
    (
        "LIGHTING AND RT",
        &[
            "VICTORY_BVH_BUILDER",
            "VICTORY_BVH_HARDWARE",
            "VICTORY_AMBIENT",
            "VICTORY_AMBIENT_RT",
        ],
    ),
    (
        "SHADOWS AND LOD",
        &[
            "VICTORY_LOD_SCALE",
            "VICTORY_SMALL_CULL",
            "VICTORY_VEHICLE_LOD_BIAS",
            "VICTORY_GRASS_SHADOWS",
            "VICTORY_SHADOW_EXTRAS",
            "VICTORY_LOW_SHADOWS",
            "VICTORY_SHADOW_CASCADES",
            "VICTORY_SHADOW_DIST",
            "VICTORY_TREE_TESS",
            "VICTORY_FOLIAGE_TIER",
            "VICTORY_LOW_VOLUMETRIC",
            "VICTORY_VOLUMETRIC_QUALITY",
            "VICTORY_TREE_QUALITY",
            "VICTORY_WORLD_DIST_SCALE",
            "VICTORY_TESS_LOW",
            "VICTORY_ITER_TIER",
        ],
    ),
];

/// What each performance preset sets, by variable and value: the rows it
/// names move to these values, and are saved with the rest.
const PRESETS: &[(&str, &[(&str, &str)])] = &[
    (
        "quality",
        &[
            ("VICTORY_LATE_MOST", "512"),
            ("VICTORY_LOD_SCALE", "1.0"),
            ("VICTORY_SMALL_CULL", "1.0"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0.0"),
            ("VICTORY_GRASS_SHADOWS", ""),
            ("VICTORY_SHADOW_EXTRAS", ""),
            ("VICTORY_KEEP_SHOWN", "1"),
            ("VICTORY_FRAMES_MOST", "1"),
        ],
    ),
    (
        // The measured bundle: 18.2 -> 22.1 fps mean in the 2026-12-03 drive.
        "balanced",
        &[
            ("VICTORY_LATE_MOST", "512"),
            ("VICTORY_LOD_SCALE", "0.35"),
            ("VICTORY_SMALL_CULL", "2.5"),
            ("VICTORY_VEHICLE_LOD_BIAS", "0.5"),
            ("VICTORY_GRASS_SHADOWS", ""),
            ("VICTORY_SHADOW_EXTRAS", ""),
            ("VICTORY_KEEP_SHOWN", "2"),
            ("VICTORY_FRAMES_MOST", "2"),
        ],
    ),
    (
        "performance",
        &[
            ("VICTORY_LATE_MOST", "384"),
            ("VICTORY_LOD_SCALE", "0.25"),
            ("VICTORY_SMALL_CULL", "3.5"),
            ("VICTORY_VEHICLE_LOD_BIAS", "1.5"),
            ("VICTORY_GRASS_SHADOWS", "0"),
            ("VICTORY_SHADOW_EXTRAS", "0"),
            ("VICTORY_KEEP_SHOWN", "2"),
            ("VICTORY_FRAMES_MOST", "2"),
        ],
    ),
];

/// (Dolores) The settings of folder `f`, as indices into [`ITEMS`].
fn folder_items(f: usize) -> Vec<usize> {
    let named = FOLDERS[f].1;
    if named.is_empty() {
        let elsewhere = |var: &str| FOLDERS.iter().any(|(_, vars)| vars.contains(&var));
        (0..ITEMS.len()).filter(|&i| !elsewhere(ITEMS[i].var)).collect()
    } else {
        named.iter().filter_map(|var| ITEMS.iter().position(|i| i.var == *var)).collect()
    }
}

/// (Dolores) A line one can pick.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Entry {
    Folder(usize),
    Action(usize),
    Back,
    Item(usize),
}

/// (Dolores) Colours of the menu's text: a byte 1..=7 in a line starts that
/// colour, [`PICKED`] at a line's start marks the line picked.
const PALETTE: [[u8; 3]; 7] = [
    [0xF2, 0xF2, 0xF2], // 1 text
    [0xFF, 0x3D, 0x5A], // 2 accent
    [0x4D, 0xE8, 0x8C], // 3 green
    [0xFF, 0xC2, 0x3D], // 4 amber
    [0xFF, 0x55, 0x55], // 5 red
    [0x5C, 0xD6, 0xFF], // 6 values
    [0x8A, 0x8A, 0x98], // 7 quiet
];
const BACKGROUND: [u8; 3] = [0x10, 0x0C, 0x12];
/// (Dolores) The accent's gradient, left to right (violet, pink, orange): the
/// rim, the title and the accent marks take the colour of their column.
const GRADIENT: [(f32, [u8; 3]); 3] = [(0.0, [0x7B, 0x5C, 0xFF]), (0.6, [0xFF, 0x2E, 0x83]), (1.0, [0xFF, 0x71, 0x4E])];
/// (Dolores) The rim's corner radius, in dots.
const RADIUS: u32 = 9;

/// (Dolores) The gradient's colour at `t` (0 left, 1 right).
fn gradient(t: f32) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let k = GRADIENT.windows(2).position(|w| t <= w[1].0).unwrap_or(GRADIENT.len() - 2);
    let ((a, ca), (b, cb)) = (GRADIENT[k], GRADIENT[k + 1]);
    let f = (t - a) / (b - a).max(1e-6);
    std::array::from_fn(|i| (f32::from(ca[i]) + (f32::from(cb[i]) - f32::from(ca[i])) * f).round() as u8)
}

/// (Dolores) How far a row `y` of a box `h` dots high is cut in at each side by
/// the rounded corners, in dots (0 away from the corners).
fn corner_inset(y: u32, h: u32) -> u32 {
    let from_edge = y.min(h.saturating_sub(1 + y));
    if from_edge >= RADIUS {
        return 0;
    }
    let r = RADIUS as f32;
    let dy = r - from_edge as f32 - 0.5;
    (r - (r * r - dy * dy).max(0.0).sqrt()).round() as u32
}
const PICKED_BAR: [u8; 3] = [0x3C, 0x16, 0x24];
const PICKED: u8 = 0x10;
const TEXT: u8 = 1;
const ACCENT: u8 = 2;
const GREEN: u8 = 3;
const AMBER: u8 = 4;
const VALUE: u8 = 6;
const QUIET: u8 = 7;

/// (Dolores) `text` in colour `c`.
fn seg(c: u8, text: &str) -> String {
    let mut s = String::with_capacity(text.len() + 1);
    s.push(char::from(c));
    s.push_str(text);
    s
}

/// (Dolores) A line without its colour bytes: the text shown.
#[cfg(test)]
fn bare(line: &str) -> String {
    line.chars().filter(|c| !matches!(*c as u32, 1..=7 | 0x10)).collect()
}

/// (Dolores) `line` cut to [`COLUMNS`] shown characters.
fn fit(line: String) -> String {
    let mut shown = 0;
    line.chars()
        .take_while(|c| {
            if matches!(*c as u32, 1..=7 | 0x10) {
                return true;
            }
            shown += 1;
            shown <= COLUMNS as usize
        })
        .collect()
}

/// (Dolores) One colour in the swap chain's format.
fn rgb_of(format: DXGI_FORMAT, [r, g, b]: [u8; 3]) -> Option<Vec<u8>> {
    Some(match format {
        DXGI_FORMAT_R8G8B8A8_UNORM => vec![r, g, b, 0xFF],
        DXGI_FORMAT_B8G8R8A8_UNORM => vec![b, g, r, 0xFF],
        DXGI_FORMAT_R10G10B10A2_UNORM => {
            let c = |v: u8| u32::from(v) * 1023 / 255;
            (c(r) | c(g) << 10 | c(b) << 20 | 3 << 30).to_le_bytes().to_vec()
        }
        DXGI_FORMAT_R16G16B16A16_FLOAT => {
            // Halves of a value in 0..=1, linear (the swap chain's is scRGB).
            let half = |v: u8| {
                let f = (f32::from(v) / 255.0).powf(2.2);
                if f <= 0.0 {
                    0u16
                } else {
                    let bits = f.to_bits();
                    let exp = ((bits >> 23) & 0xFF) as i32 - 127 + 15;
                    if exp <= 0 { 0 } else { ((exp as u16) << 10) | ((bits >> 13) & 0x3FF) as u16 }
                }
            };
            [half(r), half(g), half(b), 0x3C00].iter().flat_map(|h| h.to_le_bytes()).collect()
        }
        _ => return None,
    })
}

/// (Dolores) `text` in Windows' Arial, `em` pixels to the em (bold or not):
/// its width, height and each pixel's coverage (0..=255, rows top down),
/// rasterised by GDI in grey antialiasing. Kept by text and size. `None`
/// when GDI fails or Arial is not there.
pub(super) fn arial(text: &str, em: i32, bold: bool) -> Option<std::sync::Arc<(u32, u32, Vec<u8>)>> {
    use std::collections::HashMap;
    use windows::Win32::Foundation::{COLORREF, SIZE};
    use windows::Win32::Graphics::Gdi::*;
    static MADE: OnceLock<Mutex<HashMap<(String, i32, bool), Option<std::sync::Arc<(u32, u32, Vec<u8>)>>>>> = OnceLock::new();
    let made = MADE.get_or_init(|| Mutex::new(HashMap::new()));
    let key = (text.to_owned(), em, bold);
    if let Some(found) = made.lock().unwrap_or_else(|e| e.into_inner()).get(&key) {
        return found.clone();
    }
    let wide: Vec<u16> = text.encode_utf16().collect();
    let face: Vec<u16> = "Arial".encode_utf16().chain(Some(0)).collect();
    // SAFETY: GDI objects made, used and freed here on one thread; the DIB's
    // bits are read after GdiFlush, within its size.
    let picture = unsafe {
        let dc = CreateCompatibleDC(None);
        if dc.is_invalid() {
            return None;
        }
        // (Arial's regular face read thin over the game: all text is bold, the
        // header heavier still, synthesised by GDI.)
        let weight = if bold { FW_HEAVY.0 } else { FW_BOLD.0 } as i32;
        let font = CreateFontW(
            -em, 0, 0, 0, weight, 0, 0, 0, DEFAULT_CHARSET, OUT_TT_ONLY_PRECIS, CLIP_DEFAULT_PRECIS, ANTIALIASED_QUALITY,
            u32::from(FF_SWISS.0), windows::core::PCWSTR(face.as_ptr()),
        );
        let old_font = SelectObject(dc, HGDIOBJ(font.0));
        let mut extent = SIZE::default();
        let _ = GetTextExtentPoint32W(dc, &wide, &mut extent);
        let (w, h) = (extent.cx.max(1) as u32 + 2, extent.cy.max(1) as u32);
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: w as i32,
                biHeight: -(h as i32),
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        let mut bits: *mut core::ffi::c_void = std::ptr::null_mut();
        let picture = match CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0) {
            Ok(bitmap) if !bits.is_null() => {
                let old_bitmap = SelectObject(dc, HGDIOBJ(bitmap.0));
                SetTextColor(dc, COLORREF(0x00FF_FFFF));
                SetBkColor(dc, COLORREF(0));
                SetBkMode(dc, OPAQUE);
                let _ = TextOutW(dc, 1, 0, &wide);
                let _ = GdiFlush();
                let px = std::slice::from_raw_parts(bits as *const u8, (w * h * 4) as usize);
                // Coverage lifted a little (gamma 0.8), so thin strokes keep their weight.
                let cover: Vec<u8> = px.chunks_exact(4).map(|p| (255.0 * (f32::from(p[0].max(p[1]).max(p[2])) / 255.0).powf(0.8)) as u8).collect();
                SelectObject(dc, old_bitmap);
                let _ = DeleteObject(HGDIOBJ(bitmap.0));
                Some(std::sync::Arc::new((w, h, cover)))
            }
            _ => None,
        };
        SelectObject(dc, old_font);
        let _ = DeleteObject(HGDIOBJ(font.0));
        let _ = DeleteDC(dc);
        picture
    };
    {
        // (The stats panel's numbers change: the cache is let go when it grows.)
        let mut made = made.lock().unwrap_or_else(|e| e.into_inner());
        if made.len() > 2048 {
            made.clear();
        }
        made.insert(key, picture.clone());
    }
    picture
}

/// (Dolores) The box in colour: the rounded rim and rules in the gradient,
/// the picked line on a bar, and the text in Arial ([`arial`]), each run of
/// one colour starting at its column; the old dot letters where Arial is
/// missing. `None` for a format we cannot colour.
fn painted_styled(lines: &[String], scale: u32, format: DXGI_FORMAT, pitch: usize) -> Option<Vec<u8>> {
    // Each line's characters, their colours, and whether it is picked.
    let parsed: Vec<(Vec<u8>, Vec<usize>, bool)> = lines
        .iter()
        .map(|l| {
            let (mut text, mut colours, mut picked, mut c) = (Vec::new(), Vec::new(), false, 0usize);
            for b in l.bytes() {
                match b {
                    1..=7 => c = usize::from(b) - 1,
                    PICKED => picked = true,
                    _ => {
                        text.push(b);
                        colours.push(c);
                    }
                }
            }
            (text, colours, picked)
        })
        .collect();
    let (width, height) = size(scale);
    let (dw, dh) = (width / scale, height / scale);
    let accent: Vec<[u8; 3]> = (0..width).map(|x| gradient(x as f32 / (width - 1) as f32)).collect();
    let rules = [2 * CELL.1 + CELL.1 / 2, (3 + ROWS as u32) * CELL.1 + CELL.1 / 2];
    let inside = |x: i64, y: i64| {
        y >= 0 && y < i64::from(dh) && x >= i64::from(corner_inset(y as u32, dh)) && x < i64::from(dw - corner_inset(y as u32, dh))
    };
    // The picture in RGB first, a pixel at a time.
    let mut rgb = vec![BACKGROUND; (width * height) as usize];
    for y in 0..dh {
        let inner = y.checked_sub(RIM);
        let line = inner.and_then(|v| parsed.get((v / CELL.1) as usize));
        for x in 0..dw {
            let (xi, yi) = (i64::from(x), i64::from(y));
            if !inside(xi, yi) {
                continue;
            }
            let rim = !(inside(xi - 1, yi) && inside(xi + 1, yi) && inside(xi, yi - 1) && inside(xi, yi + 1));
            let colour: Option<[u8; 3]> = if rim {
                Some(accent[(x * scale) as usize])
            } else if let (Some(v), Some((_, _, picked))) = (inner, line) {
                if *picked && x + 2 >= RIM && x + 2 < dw - RIM + 2 {
                    Some(if x + 2 < RIM + 1 { accent[(x * scale) as usize] } else { PICKED_BAR })
                } else if rules.contains(&v) && x >= RIM && x < dw - RIM {
                    Some(PALETTE[6])
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(c) = colour {
                for py in y * scale..(y + 1) * scale {
                    for px in x * scale..(x + 1) * scale {
                        rgb[(py * width + px) as usize] = c;
                    }
                }
            }
        }
    }
    // The text: runs of one colour, each from its column, blended over what is there.
    let em = (CELL.1 * scale) as i32;
    for (row, (text, colours, picked)) in parsed.iter().enumerate() {
        let mut col = 0;
        while col < text.len() {
            if text[col] == b' ' {
                col += 1;
                continue;
            }
            let c = colours[col];
            let mut end = col + 1;
            while end < text.len() && colours[end] == c {
                end += 1;
            }
            let run = String::from_utf8_lossy(&text[col..end]).trim_end().to_owned();
            let colour = |x: u32| -> [u8; 3] {
                if *picked && c == 6 {
                    PALETTE[0]
                } else if c == 1 {
                    accent[(x.min(width - 1)) as usize]
                } else {
                    PALETTE[c]
                }
            };
            let x0 = (RIM + col as u32 * CELL.0) * scale;
            let y0 = (RIM + row as u32 * CELL.1) * scale;
            let bold = row == 0 && c == 1;
            match arial(&run, em, bold) {
                Some(glyphs) => {
                    let (gw, gh, cover) = &*glyphs;
                    let top = y0 as i64 - i64::from(scale);
                    for gy in 0..*gh {
                        let py = top + i64::from(gy);
                        if py < i64::from(RIM * scale) || py >= i64::from(height - RIM * scale) {
                            continue;
                        }
                        for gx in 0..*gw {
                            let px = x0 + gx;
                            if px >= width - RIM * scale {
                                break;
                            }
                            let a = u32::from(cover[(gy * gw + gx) as usize]);
                            if a == 0 {
                                continue;
                            }
                            let at = (py as u32 * width + px) as usize;
                            let (fg, bg) = (colour(px), rgb[at]);
                            rgb[at] = std::array::from_fn(|i| ((u32::from(fg[i]) * a + u32::from(bg[i]) * (255 - a)) / 255) as u8);
                        }
                    }
                }
                None => {
                    // The dot letters, as before.
                    for (k, &ch) in text[col..end].iter().enumerate() {
                        let g = glyph(ch.to_ascii_uppercase());
                        for gy in 0..GLYPH.1 {
                            for gx in 0..GLYPH.0 {
                                if (g[gy as usize] >> (GLYPH.0 - 1 - gx)) & 1 == 0 {
                                    continue;
                                }
                                let (bx, by) = (x0 + (k as u32 * CELL.0 + gx) * scale, y0 + gy * scale);
                                for py in by..by + scale {
                                    for px in bx..(bx + scale).min(width) {
                                        rgb[(py * width + px) as usize] = colour(px);
                                    }
                                }
                            }
                        }
                    }
                }
            }
            col = end;
        }
    }
    // In the swap chain's format.
    let mut formats: std::collections::HashMap<[u8; 3], Vec<u8>> = std::collections::HashMap::new();
    let bytes = rgb_of(format, BACKGROUND)?.len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height {
        for x in 0..width {
            let c = rgb[(y * width + x) as usize];
            let px = match formats.get(&c) {
                Some(p) => p,
                None => {
                    let p = rgb_of(format, c)?;
                    formats.entry(c).or_insert(p)
                }
            };
            let at = y as usize * pitch + x as usize * bytes;
            out[at..at + bytes].copy_from_slice(px);
        }
    }
    Some(out)
}

fn get(var: &str) -> String {
    std::env::var(var).unwrap_or_default()
}

/// Where the menu saves: the file `VICTORY_MENU_FILE` names (`victory_core`
/// defaults it to `victory-settings.txt` beside `victory.toml`); else, for a
/// test or a start without a config, the one `victory play` reads at every
/// start, `victory-settings.txt` in `VICTORY_HOME` or `%LOCALAPPDATA%\victory`.
fn settings_file() -> Option<std::path::PathBuf> {
    let set = |name: &str| std::env::var_os(name).filter(|v| !v.is_empty()).map(std::path::PathBuf::from);
    set("VICTORY_MENU_FILE")
        .or_else(|| set("VICTORY_HOME").map(|home| home.join("victory-settings.txt")))
        .or_else(|| set("LOCALAPPDATA").map(|base| base.join("victory").join("victory-settings.txt")))
}

/// The index of `value` among the item's values (an unknown value: shown as
/// itself, at the end).
fn index_of(item: &Item, value: &str) -> Option<usize> {
    item.values.iter().position(|(v, _)| *v == value)
}

/// What the menu shows for `value`: its label, an unknown value as itself,
/// and a value the launcher did not set (a start without play-best.ps1) as
/// "NOT SET" rather than a blank.
fn shown_value(item: &Item, value: &str) -> String {
    match index_of(item, value) {
        Some(i) => item.values[i].1.to_owned(),
        None if value.is_empty() => "NOT SET".to_owned(),
        None => value.to_ascii_uppercase(),
    }
}

/// Keys pressed, gathered on a thread of their own every 10 ms: a frame
/// lasts 50 ms and more, and a short press would fall between two frames.
fn keys() -> &'static Mutex<Vec<u16>> {
    static KEYS: OnceLock<Mutex<Vec<u16>>> = OnceLock::new();
    KEYS.get_or_init(|| {
        let _ = std::thread::Builder::new().name("settings menu keys".into()).spawn(|| {
            const WATCHED: [u16; 8] = [VK_F1, VK_UP, VK_DOWN, VK_LEFT, VK_RIGHT, VK_RETURN, VK_ESCAPE, VK_BACK];
            let mut was = [false; WATCHED.len()];
            let mut pad = PadHeld::default();
            loop {
                std::thread::sleep(Duration::from_millis(10));
                let mut process = 0;
                // SAFETY: plain queries; room for the answer.
                unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
                let ours = process == std::process::id();
                let mut pressed = Vec::new();
                for (i, &vk) in WATCHED.iter().enumerate() {
                    // SAFETY: a plain query.
                    let down = ours && unsafe { GetAsyncKeyState(i32::from(vk)) } < 0;
                    if down && !was[i] {
                        pressed.push(vk);
                    }
                    was[i] = down;
                }
                if ours {
                    pad.presses(&mut pressed);
                } else {
                    // The streamed output's window is not the title's: the
                    // pad's chords still drive our menu, as LB+RB+Back does
                    // the panel (they do not need the window in front).
                    pad.presses(&mut pressed);
                }
                if !pressed.is_empty() {
                    keys().lock().unwrap_or_else(|e| e.into_inner()).extend(pressed);
                }
            }
        });
        Mutex::new(Vec::new())
    })
}

/// The pad's buttons on the last look, for one action per press.
#[derive(Default)]
struct PadHeld {
    buttons: u16,
}

impl PadHeld {
    /// Adds the pad's presses as menu keys: the `LB+RB` chords whether the
    /// menu is open or not, and D-pad/A/B as the menu's own keys while it is.
    /// A chord's direction picks a preset, not a row, so it does not move too.
    fn presses(&mut self, out: &mut Vec<u16>) {
        // The title's own pad path (including a DualSense over HID) has
        // already resolved the buttons; the physical XInput state need not
        // carry Start. Fall back to XInput only before the title has read it.
        let mut buttons = crate::external::pad_buttons_snapshot();
        if buttons == 0 {
            for slot in 0..4 {
                let mut state: XINPUT_STATE = unsafe { std::mem::zeroed() };
                // SAFETY: room for the state; an unplugged slot answers non-zero.
                if unsafe { XInputGetState(slot, &mut state) } == 0 {
                    buttons = state.Gamepad.wButtons;
                    break;
                }
            }
        }
        const CHORD: u16 = XINPUT_GAMEPAD_LEFT_SHOULDER | XINPUT_GAMEPAD_RIGHT_SHOULDER;
        let pressed = buttons & !self.buttons;
        let began = buttons & CHORD == CHORD && self.buttons & CHORD != CHORD;
        self.buttons = buttons;
        if pressed == 0 {
            return;
        }
        if buttons & CHORD == CHORD {
            // A button held before the chord (Start first, then LB+RB) is not
            // a new press: take it when the chord became complete too.
            for (button, key) in [
                (XINPUT_GAMEPAD_START, VK_PERF_PAGE),
                (XINPUT_GAMEPAD_Y, VK_FG_TOGGLE),
                (XINPUT_GAMEPAD_DPAD_UP, VK_PRESET_PREV),
                (XINPUT_GAMEPAD_DPAD_DOWN, VK_PRESET_NEXT),
            ] {
                if pressed & button != 0 || (began && buttons & button != 0) {
                    if key == VK_PERF_PAGE {
                        tracing::info!(?buttons, "settings menu: pad LB+RB+Start");
                    }
                    out.push(key);
                }
            }
            return;
        }
        if !crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed) {
            return;
        }
        for (button, key) in [
            (XINPUT_GAMEPAD_DPAD_UP, VK_UP),
            (XINPUT_GAMEPAD_DPAD_DOWN, VK_DOWN),
            (XINPUT_GAMEPAD_DPAD_LEFT, VK_LEFT),
            (XINPUT_GAMEPAD_DPAD_RIGHT, VK_RIGHT),
            (XINPUT_GAMEPAD_A, VK_RETURN),
            (XINPUT_GAMEPAD_B, VK_ESCAPE),
        ] {
            if pressed & button != 0 {
                out.push(key);
            }
        }
    }
}

/// The box's size in pixels.
const fn size(scale: u32) -> (u32, u32) {
    ((COLUMNS * CELL.0 + 2 * RIM) * scale, (LINES * CELL.1 + 2 * RIM) * scale)
}

fn lit(lines: &[String], x: u32, y: u32) -> bool {
    let (Some(x), Some(y)) = (x.checked_sub(RIM), y.checked_sub(RIM)) else {
        return false;
    };
    if x % CELL.0 >= GLYPH.0 || y % CELL.1 >= GLYPH.1 || x / CELL.0 >= COLUMNS {
        return false;
    }
    let Some(&c) = lines.get((y / CELL.1) as usize).and_then(|l| l.as_bytes().get((x / CELL.0) as usize)) else {
        return false;
    };
    (glyph(c.to_ascii_uppercase())[(y % CELL.1) as usize] >> (GLYPH.0 - 1 - x % CELL.0)) & 1 != 0
}

fn painted(lines: &[String], scale: u32, colours: [&[u8]; 2], pitch: usize) -> Vec<u8> {
    let (width, height) = size(scale);
    let bytes = colours[0].len();
    let mut out = vec![0; pitch * height as usize];
    for y in 0..height / scale {
        let top = pitch * (y * scale) as usize;
        for x in 0..width / scale {
            let colour = colours[usize::from(lit(lines, x, y))];
            for i in 0..scale {
                let at = top + (x * scale + i) as usize * bytes;
                out[at..at + bytes].copy_from_slice(colour);
            }
        }
        for i in 1..scale as usize {
            out.copy_within(top..top + pitch, top + i * pitch);
        }
    }
    out
}

struct Buffers {
    format: DXGI_FORMAT,
    scale: u32,
    pitch: u32,
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    card: ID3D12Resource,
    turn: usize,
    fresh: bool,
    /// The card's buffer was copied into before (it is in the copy-source state;
    /// at first it is in the common state, promoted by the first copy).
    used: bool,
}

// SAFETY: free-threaded resources, and memory only written under the presenter's lock.
unsafe impl Send for Buffers {}

impl Buffers {
    fn new(host: &Host, format: DXGI_FORMAT, scale: u32) -> Option<Buffers> {
        let (width, height) = size(scale);
        let pitch = (width * colours(format)?[0].len() as u32).next_multiple_of(256);
        let bytes = u64::from(pitch) * u64::from(height);
        let uploads = (0..UPLOADS).map(|_| host.upload_buffer(bytes)).collect::<Option<Vec<_>>>()?;
        let heap = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut card: Option<ID3D12Resource> = None;
        // SAFETY: plain creation of a buffer.
        unsafe {
            host.device
                .CreateCommittedResource(&heap, D3D12_HEAP_FLAG_NONE, &desc, D3D12_RESOURCE_STATE_COMMON, None, &mut card)
                .ok()?;
        }
        Some(Buffers { format, scale, pitch, uploads, card: card?, turn: 0, fresh: false, used: false })
    }

    fn write(&mut self, lines: &[String]) {
        let Some(colours) = colours(self.format) else { return };
        // (Dolores) The menu in colour.
        let styled = painted_styled(lines, self.scale, self.format, self.pitch as usize);
        let picture = styled.unwrap_or_else(|| painted(lines, self.scale, colours, self.pitch as usize));
        self.turn = (self.turn + 1) % UPLOADS;
        // SAFETY: a mapped upload buffer of the picture's size, which the card read frames ago.
        unsafe { std::ptr::copy_nonoverlapping(picture.as_ptr(), self.uploads[self.turn].1, picture.len()) }
        self.fresh = true;
    }
}

/// The menu of a presenter.
pub(super) struct Menu {
    /// The values chosen, by item (as at start until changed).
    values: Vec<String>,
    /// The values at start.
    started: Vec<String>,
    /// (Dolores) The folder open (`None`: the folders and actions), and the line picked in it.
    page: Option<usize>,
    at: usize,
    note: String,
    changed: bool,
    buffers: Option<Buffers>,
    failed: bool,
}

/// The pad's `LB+RB+Start` (the panel sees it with the physical XInput state
/// that also carries `LB+RB+Back`) asks for the performance page: set here,
/// taken by the menu's next look.
static PERFORMANCE_WANTED: AtomicBool = AtomicBool::new(false);

/// Opens the F1 menu on its performance page, from the pad's chord.
pub(super) fn request_performance() {
    PERFORMANCE_WANTED.store(true, Ordering::Relaxed);
    crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
}

impl Menu {
    pub(super) fn new() -> Menu {
        let off = std::env::var_os("VICTORY_MENU").is_some_and(|v| v == "0");
        // Start the key thread now: F1 must be seen while the menu is closed.
        if !off {
            let _ = keys();
        }
        // `VICTORY_MENU_OPEN=1`: shown from the start (to look at it in a run nobody presses keys in).
        if std::env::var_os("VICTORY_MENU_OPEN").is_some_and(|v| v == "1") {
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
        }
        let values: Vec<String> = ITEMS.iter().map(|i| get(i.var)).collect();
        Menu { started: values.clone(), values, page: None, at: 0, note: String::new(), changed: true, buffers: None, failed: off }
    }

    fn open() -> bool {
        crate::SETTINGS_MENU_OPEN.load(Ordering::Relaxed)
    }

    /// (Dolores) The lines one can pick on the page shown.
    fn entries(&self) -> Vec<Entry> {
        match self.page {
            None => (0..FOLDERS.len()).map(Entry::Folder).chain((0..ACTIONS.len()).map(Entry::Action)).collect(),
            Some(f) => std::iter::once(Entry::Back).chain(folder_items(f).into_iter().map(Entry::Item)).collect(),
        }
    }

    fn lines(&self) -> Vec<String> {
        let entries = self.entries();
        let total = entries.len();
        let first = self.at.saturating_sub(ROWS / 2).min(total.saturating_sub(ROWS));
        let (title, keys) = ("DOLORES SETTINGS", "F1 CLOSES");
        let mut out = vec![
            seg(ACCENT, title) + &" ".repeat(COLUMNS as usize - title.len() - keys.len()) + &seg(QUIET, keys),
            match self.page {
                None => seg(QUIET, "UP/DOWN PICK   ENTER OPENS   ESC CLOSES"),
                Some(f) => seg(VALUE, FOLDERS[f].0) + &seg(QUIET, "   LEFT/RIGHT CHANGE   ESC BACK"),
            },
            String::new(),
        ];
        for row in first..(first + ROWS).min(total) {
            let line = match entries[row] {
                Entry::Folder(f) => {
                    let changed = folder_items(f).iter().filter(|&&i| self.values[i] != self.started[i]).count();
                    let count = folder_items(f).len();
                    seg(TEXT, &format!(" {:<30}", FOLDERS[f].0))
                        + &seg(QUIET, &format!("{count:>2} SETTINGS  "))
                        + &if changed > 0 { seg(AMBER, &format!("{changed} CHANGED  ")) } else { String::new() }
                        + &seg(ACCENT, ">")
                }
                Entry::Action(a) => {
                    let c = match a {
                        0 => GREEN,
                        RESET => AMBER,
                        CLOSE => QUIET,
                        _ => TEXT,
                    };
                    seg(c, &format!(" {}", ACTIONS[a]))
                }
                Entry::Back => seg(QUIET, " < BACK"),
                Entry::Item(i) => {
                    let item = &ITEMS[i];
                    let value = &self.values[i];
                    let changed = *value != self.started[i];
                    let tag = if item.live {
                        seg(GREEN, " LIVE")
                    } else if item.var == "VICTORY_PERF_PRESET" {
                        // (Its runtime rows change now; its LOD/shadow rows wait.)
                        seg(AMBER, " MIXED")
                    } else {
                        String::new()
                    };
                    seg(TEXT, &format!(" {:<29} ", item.label))
                        + &seg(VALUE, &format!("< {} >", shown_value(item, value)))
                        + &if changed { seg(AMBER, " *") } else { String::new() }
                        + &tag
                }
            };
            let line = if row == self.at { char::from(PICKED).to_string() + &line } else { line };
            out.push(fit(line));
        }
        while out.len() < 3 + ROWS {
            out.push(String::new());
        }
        out.push(String::new());
        let picked = entries.get(self.at).copied();
        let about = if self.page.is_none() && picked == Some(Entry::Action(RESET)) { ABOUT_RESET } else { [""; 3] };
        out.extend(about.iter().map(|l| if l.is_empty() { String::new() } else { seg(QUIET, l) }));
        out.push(if self.note.is_empty() {
            seg(QUIET, "* CHANGED: GREEN LIVE = NOW; OTHERS NEXT START")
        } else {
            seg(AMBER, &self.note)
        });
        out.push(seg(QUIET, REPO));
        out
    }

    /// Changes item `i` by `step` (+1 / -1) through its values.
    fn change(&mut self, i: usize, step: isize) {
        let item = &ITEMS[i];
        let n = item.values.len() as isize;
        let now = index_of(item, &self.values[i]).map_or(-1, |x| x as isize);
        let next = if now < 0 { if step > 0 { 0 } else { n - 1 } } else { (now + step).rem_euclid(n) };
        let value = item.values[next as usize].0.to_owned();
        self.values[i] = value.clone();
        if item.var == "VICTORY_PERF_PRESET" {
            self.apply_preset(&value);
        } else if item.live {
            self.apply_live(i);
        }
        self.note.clear();
    }

    /// The rows of a performance preset set as if each had been changed by
    /// hand: the preset row itself stays the one picked.
    fn apply_preset(&mut self, name: &str) {
        let Some((_, rows)) = PRESETS.iter().find(|(n, _)| *n == name) else {
            return;
        };
        for (var, value) in *rows {
            let Some(i) = ITEMS.iter().position(|item| item.var == *var) else {
                continue;
            };
            self.values[i] = (*value).to_owned();
            if ITEMS[i].live {
                self.apply_live(i);
            }
        }
    }

    /// The pad's LB+RB+D-pad: the performance preset before or after this one.
    fn step_preset(&mut self, step: isize) {
        if let Some(i) = ITEMS.iter().position(|item| item.var == "VICTORY_PERF_PRESET") {
            self.change_and_save(i, step);
        }
    }

    /// A setting the build reads at each use: changed in this run's environment at once.
    fn apply_live(&self, i: usize) {
        let (var, value) = (ITEMS[i].var, &self.values[i]);
        // SAFETY: the variables changed here are read by this build with
        // std::env::var at each use; Windows' environment block is locked by
        // the process heap's routines, and std holds its own lock.
        unsafe {
            if value.is_empty() {
                std::env::remove_var(var);
            } else {
                std::env::set_var(var, value);
            }
        }
        if var == "VICTORY_PANEL" {
            super::panel::show_value(value);
        }
        if var == "VICTORY_FRAMEGEN_PAUSED" {
            crate::framegen::set_paused(value == "1");
        }
        if var == "VICTORY_LATE_MOST" {
            if let Ok(n) = value.parse::<usize>() {
                crate::host::set_late_most(n);
            }
        }
        if var == "VICTORY_FRAMES_MOST" {
            if let Ok(n) = value.parse::<usize>() {
                crate::queue::set_frames_most(n);
            }
        }
        if var == "VICTORY_SWEEP_EVERY_MS" {
            if let Ok(n) = value.parse::<u64>() {
                crate::host::set_sweep_every_ms(n);
            }
        }
        if var == "VICTORY_SWEEP_PRESSED_MS" {
            if let Ok(n) = value.parse::<u64>() {
                crate::host::set_sweep_pressed_ms(n);
            }
        }
        if var == "VICTORY_KEEP_SHOWN" {
            if let Ok(n) = value.parse::<u8>() {
                crate::descriptor::host::set_keep_shown(n);
            }
        }
        if var == "VICTORY_AMBIENT" || var == "VICTORY_AMBIENT_RT" {
            if var == "VICTORY_AMBIENT_RT" {
                crate::ambient::refresh_band();
            }
            crate::ambient::refresh();
        }
    }

    /// Writes the changed values over those in the settings file.
    fn save(&mut self) -> bool {
        let Some(path) = settings_file() else {
            self.note = "NO FOLDER FOR THE SETTINGS FILE".to_owned();
            return false;
        };
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let mut kept: Vec<(String, String)> = std::fs::read_to_string(&path)
            .unwrap_or_default()
            .lines()
            .filter_map(|l| l.split_once('=').map(|(k, v)| (k.trim().to_owned(), v.trim().to_owned())))
            .filter(|(k, _)| k.starts_with("VICTORY_"))
            .collect();
        for (i, item) in ITEMS.iter().enumerate() {
            if self.values[i] == self.started[i] {
                continue;
            }
            kept.retain(|(k, _)| k != item.var);
            kept.push((item.var.to_owned(), self.values[i].clone()));
        }
        let mut text = String::from("# Saved by the F1 menu; applied over the play settings at every start (an empty value: unset).\r\n");
        for (k, v) in &kept {
            text.push_str(&format!("{k}={v}\r\n"));
        }
        match std::fs::write(&path, text) {
            Ok(()) => {
                tracing::info!(path = %path.display(), "settings menu: saved");
                self.started = self.values.clone();
                self.note = if std::env::var_os("VICTORY_MENU_FILE").is_some() {
                    "SAVED. APPLIES AT THE NEXT START"
                } else {
                    // Started some other way (a script, another launcher): the file
                    // `victory play` reads at every start, which this start did not.
                    "SAVED. APPLIES WHEN VICTORY.EXE STARTS THE GAME"
                }
                .to_owned();
                true
            }
            Err(e) => {
                tracing::warn!(error = %e, "settings menu: not saved");
                self.note = "COULD NOT SAVE THE SETTINGS FILE".to_owned();
                false
            }
        }
    }

    /// Removes the settings file: the launcher's own settings at the next start.
    fn reset(&mut self) {
        if let Some(path) = settings_file() {
            let _ = std::fs::remove_file(path);
        }
        self.note = "RESET. PLAY DEFAULTS AT THE NEXT START".to_owned();
    }

    /// Changes a setting and saves it at once: many players changed settings and closed the
    /// menu without the save line, and lost them.
    fn change_and_save(&mut self, i: usize, step: isize) {
        self.change(i, step);
        if self.save() && ITEMS[i].live {
            self.note = "SAVED. ON NOW".to_owned();
        }
    }

    /// A frame was presented: the keys pressed since the last one.
    pub(super) fn frame(&mut self) {
        if self.failed {
            return;
        }
        if PERFORMANCE_WANTED.swap(false, Ordering::Relaxed) {
            crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
            self.page = Some(PERFORMANCE);
            self.at = usize::from(!folder_items(PERFORMANCE).is_empty());
            self.note.clear();
            self.changed = true;
        }
        let pressed = std::mem::take(&mut *keys().lock().unwrap_or_else(|e| e.into_inner()));
        if pressed.is_empty() {
            return;
        }
        for vk in pressed {
            // The pad's chords work whether the F1 menu is open or not.
            if vk == VK_FG_TOGGLE {
                let paused = !crate::framegen::paused();
                crate::framegen::set_paused(paused);
                self.note = if paused { "FRAME GENERATION PAUSED" } else { "FRAME GENERATION ON" }.to_owned();
                self.changed = true;
                continue;
            }
            if vk == VK_PRESET_PREV || vk == VK_PRESET_NEXT {
                self.step_preset(if vk == VK_PRESET_PREV { -1 } else { 1 });
                self.changed = true;
                continue;
            }
            if vk == VK_PERF_PAGE {
                let open = Self::open();
                if open && self.page == Some(PERFORMANCE) {
                    crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                } else {
                    crate::SETTINGS_MENU_OPEN.store(true, Ordering::Relaxed);
                    self.page = Some(PERFORMANCE);
                    // The first setting, after the BACK line.
                    self.at = usize::from(!folder_items(PERFORMANCE).is_empty());
                }
                self.note.clear();
                self.changed = true;
                continue;
            }
            let open = Self::open();
            // (Dolores) Esc in a folder goes back; on the first page it closes.
            if vk == VK_F1 || (open && vk == VK_ESCAPE && self.page.is_none()) {
                crate::SETTINGS_MENU_OPEN.store(!open && vk == VK_F1, Ordering::Relaxed);
                self.note.clear();
                self.changed = true;
                continue;
            }
            if !open {
                continue;
            }
            let entries = self.entries();
            let total = entries.len();
            let picked = entries.get(self.at).copied();
            match (vk, picked) {
                (VK_UP, _) => self.at = (self.at + total - 1) % total,
                (VK_DOWN, _) => self.at = (self.at + 1) % total,
                (VK_RIGHT | VK_RETURN, Some(Entry::Folder(f))) => (self.page, self.at) = (Some(f), usize::from(!folder_items(f).is_empty())),
                (VK_ESCAPE | VK_BACK, _) | (VK_LEFT | VK_RETURN, Some(Entry::Back)) => {
                    if let Some(f) = self.page {
                        (self.page, self.at) = (None, f);
                    } else if vk == VK_ESCAPE {
                        crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
                    }
                }
                (VK_LEFT, Some(Entry::Item(i))) => self.change_and_save(i, -1),
                (VK_RIGHT | VK_RETURN, Some(Entry::Item(i))) => self.change_and_save(i, 1),
                (VK_RETURN, Some(Entry::Action(a))) => match a {
                    0 => {
                        self.save();
                    }
                    RESET => self.reset(),
                    _ => crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed),
                },
                _ => {}
            }
            self.changed = true;
        }
    }

    /// Records the copy of the box onto `back` (in the copy-destination state).
    pub(super) fn draw(&mut self, host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), format: DXGI_FORMAT) {
        if self.failed || !Self::open() {
            return;
        }
        // Our own copies are not part of a recorded frame (the recorder is in diagnostics builds).
        #[cfg(feature = "diagnostics")]
        let _ours = crate::replay::record::unrecorded();
        let scale = (height / 540).max(1);
        if self.buffers.as_ref().is_none_or(|b| (b.format, b.scale) != (format, scale)) {
            std::mem::forget(self.buffers.take());
            self.buffers = Buffers::new(host, format, scale);
            self.failed = self.buffers.is_none();
            if self.failed {
                // Not shown, so not taking the title's keyboard and mouse either.
                crate::SETTINGS_MENU_OPEN.store(false, Ordering::Relaxed);
            }
            self.changed = true;
        }
        let lines = if self.changed { Some(self.lines()) } else { None };
        let Some(buffers) = &mut self.buffers else { return };
        if let Some(lines) = lines {
            self.changed = false;
            buffers.write(&lines);
        }
        let (w, h) = size(scale);
        let (w, h) = (w.min(width), h.min(height));
        let (x, y) = ((width - w) / 2, (height - h) / 2);
        let list = &list.list;
        // SAFETY: an open list and live resources; the box lies within both.
        unsafe {
            if std::mem::take(&mut buffers.fresh) {
                if std::mem::replace(&mut buffers.used, true) {
                    list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_SOURCE, D3D12_RESOURCE_STATE_COPY_DEST)]);
                }
                list.CopyResource(&buffers.card, &buffers.uploads[buffers.turn].0);
                list.ResourceBarrier(&[transition(&buffers.card, D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE)]);
            }
            let from = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(&buffers.card),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                        Offset: 0,
                        Footprint: D3D12_SUBRESOURCE_FOOTPRINT { Format: format, Width: size(scale).0, Height: size(scale).1, Depth: 1, RowPitch: buffers.pitch },
                    },
                },
            };
            let to = D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(back),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
            };
            if h < 2 * RADIUS * scale {
                let part = D3D12_BOX { left: 0, top: 0, front: 0, right: w, bottom: h, back: 1 };
                list.CopyTextureRegion(&to, x, y, 0, &from, Some(&part));
            } else {
                // (Dolores) Rounded corners: the rows near the top and bottom
                // are copied cut in, so the game shows past the corners.
                let dh = h / scale;
                let mut row = 0;
                while row < dh {
                    let inset = corner_inset(row, dh);
                    let mut end = row + 1;
                    while end < dh && corner_inset(end, dh) == inset {
                        end += 1;
                    }
                    let (l, r) = ((inset * scale).min(w / 2), w.saturating_sub(inset * scale));
                    let part = D3D12_BOX { left: l, top: row * scale, front: 0, right: r, bottom: (end * scale).min(h), back: 1 };
                    list.CopyTextureRegion(&to, x + l, y + row * scale, 0, &from, Some(&part));
                    row = end;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn menu() -> Menu {
        let values: Vec<String> = ITEMS.iter().map(|i| i.values[0].0.to_owned()).collect();
        Menu { started: values.clone(), values, page: None, at: 0, note: String::new(), changed: false, buffers: None, failed: false }
    }

    /// Tests that save take this, and point `VICTORY_MENU_FILE` at a file of
    /// their own: a change saves at once, into what would be the player's real
    /// settings file otherwise.
    static ENV: Mutex<()> = Mutex::new(());

    /// A temp folder for one test's settings file, with the variable set to it.
    fn temp_settings(name: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join(name);
        // SAFETY: under ENV; no other test in this crate reads the variable.
        unsafe { std::env::set_var("VICTORY_MENU_FILE", &file) };
        (dir, file)
    }

    #[test]
    fn a_change_is_saved_at_once() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, file) = temp_settings("victory-settings.txt");
        let mut menu = menu();
        let aspect = ITEMS.iter().position(|i| i.var == "VICTORY_ASPECT").expect("in the menu");
        menu.change_and_save(aspect, 1);
        let text = std::fs::read_to_string(&file).expect("saved without a save line");
        assert!(text.contains("VICTORY_ASPECT=21:9"), "{text}");
        assert_eq!(menu.note, "SAVED. APPLIES AT THE NEXT START");
        // Every note fits the box and has its letters.
        for note in [
            menu.note.as_str(),
            "SAVED. ON NOW",
            "SAVED. APPLIES WHEN VICTORY.EXE STARTS THE GAME",
            "NO FOLDER FOR THE SETTINGS FILE",
            "RESET. PLAY DEFAULTS AT THE NEXT START",
        ] {
            assert!(note.len() <= COLUMNS as usize, "{note}");
            assert!(note.bytes().all(|c| glyph(c) != glyph(b'#')), "{note}");
        }
    }

    /// Every page and every pick: the box's line count, lines that fit, a
    /// picture for every character, the note and link at the bottom.
    #[test]
    fn every_page_fits_and_every_character_has_a_picture() {
        let mut m = menu();
        for page in std::iter::once(None).chain((0..FOLDERS.len()).map(Some)) {
            m.page = page;
            for at in 0..m.entries().len() {
                m.at = at;
                for note in ["", "SAVED. APPLIES AT THE NEXT START"] {
                    m.note = note.to_owned();
                    let lines = m.lines();
                    assert_eq!(lines.len(), LINES as usize);
                    for line in &lines {
                        let shown = bare(line);
                        assert!(shown.len() <= COLUMNS as usize, "{shown}");
                        for c in shown.bytes() {
                            assert_ne!(glyph(c.to_ascii_uppercase()), glyph(b'#'), "{shown}: {}", c as char);
                        }
                    }
                    let n = lines.len();
                    assert_eq!(bare(&lines[n - 1]), REPO);
                    assert!(bare(&lines[n - 2]).starts_with("* CHANGED") || bare(&lines[n - 2]) == note);
                    let about: Vec<String> = lines[n - 5..n - 2].iter().map(|l| bare(l)).collect();
                    let picked = m.entries()[at];
                    if page.is_none() && picked == Entry::Action(RESET) {
                        assert_eq!(about, ABOUT_RESET);
                    } else {
                        assert!(about.iter().all(String::is_empty), "{about:?}");
                    }
                }
            }
        }
        assert_eq!(ACTIONS[RESET], "RESET ALL TO PLAY DEFAULTS");
        assert_eq!(ACTIONS[CLOSE], "CLOSE");
    }

    /// Every setting is in exactly one folder, and every variable a folder
    /// names is a setting.
    #[test]
    fn every_setting_in_one_folder() {
        let mut seen = vec![0; ITEMS.len()];
        for f in 0..FOLDERS.len() {
            for i in folder_items(f) {
                seen[i] += 1;
            }
        }
        assert!(seen.iter().all(|&n| n == 1), "{seen:?}");
        for (_, vars) in FOLDERS {
            for var in vars {
                assert!(ITEMS.iter().any(|i| i.var == *var), "{var}");
            }
        }
    }

    /// Opening a folder, changing a setting, and going back.
    #[test]
    fn folders_open_and_close() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, _file) = temp_settings("dolores-menu-test.txt");
        let mut m = menu();
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_F1, VK_RETURN]);
        m.frame();
        assert_eq!((m.page, m.at), (Some(0), 1));
        let i = folder_items(0)[0];
        let before = m.values[i].clone();
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_RIGHT]);
        m.frame();
        assert_ne!(m.values[i], before);
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_ESCAPE]);
        m.frame();
        assert_eq!((m.page, m.at), (None, 0));
        assert!(Menu::open());
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_ESCAPE]);
        m.frame();
        assert!(!Menu::open());
    }

    #[test]
    fn values_cycle_both_ways() {
        let mut m = menu();
        let n = ITEMS[0].values.len();
        for _ in 0..n {
            m.change(0, 1);
        }
        assert_eq!(m.values[0], ITEMS[0].values[0].0);
        m.change(0, -1);
        assert_eq!(m.values[0], ITEMS[0].values[n - 1].0);
    }

    /// (Dolores) The gradient's ends and middle, and corners cut in only near
    /// the top and bottom.
    #[test]
    fn gradient_and_corners() {
        assert_eq!(gradient(0.0), [0x7B, 0x5C, 0xFF]);
        assert_eq!(gradient(0.6), [0xFF, 0x2E, 0x83]);
        assert_eq!(gradient(1.0), [0xFF, 0x71, 0x4E]);
        let h = 100;
        assert!(corner_inset(0, h) >= 2 && corner_inset(h - 1, h) == corner_inset(0, h));
        assert_eq!(corner_inset(RADIUS, h), 0);
        assert_eq!(corner_inset(h / 2, h), 0);
        assert!((0..RADIUS).all(|y| corner_inset(y, h) >= corner_inset(y + 1, h)));
    }

    /// The picture: as large as the box, the rim in the accent colour.
    #[test]
    fn the_box_is_painted_in_colour() {
        let lines = menu().lines();
        let (width, height) = size(1);
        let pitch = (width * 4).next_multiple_of(256) as usize;
        let p = painted_styled(&lines, 1, DXGI_FORMAT_R8G8B8A8_UNORM, pitch).unwrap();
        assert_eq!(p.len(), pitch * height as usize);
        // The top row's middle is rim, in the gradient; its corner is background.
        let mid = (width / 2) as usize * 4;
        let g = gradient((width / 2) as f32 / (width - 1) as f32);
        assert_eq!(&p[mid..mid + 3], &g);
        assert_eq!(&p[..3], &BACKGROUND);
    }

    /// The menu offers the graphics folder, the performance page and the
    /// shadow/LOD switches ported from xmem.
    #[test]
    fn the_menu_offers_graphics_performance_and_shadows() {
        let vars: Vec<&str> = ITEMS.iter().map(|i| i.var).collect();
        for var in [
            "VICTORY_ASPECT",
            "VICTORY_HUD_LINES",
            "VICTORY_PANEL",
            "VICTORY_FRAMEGEN_PAUSED",
            "VICTORY_PERF_PRESET",
            "VICTORY_LATE_MOST",
            "VICTORY_LOD_SCALE",
            "VICTORY_SMALL_CULL",
            "VICTORY_VEHICLE_LOD_BIAS",
            "VICTORY_GRASS_SHADOWS",
            "VICTORY_SHADOW_EXTRAS",
            "VICTORY_LOW_SHADOWS",
            "VICTORY_SHADOW_CASCADES",
            "VICTORY_SHADOW_DIST",
            "VICTORY_TREE_TESS",
            "VICTORY_FOLIAGE_TIER",
            "VICTORY_LOW_VOLUMETRIC",
            "VICTORY_VOLUMETRIC_QUALITY",
            "VICTORY_TREE_QUALITY",
            "VICTORY_WORLD_DIST_SCALE",
            "VICTORY_TESS_LOW",
            "VICTORY_ITER_TIER",
            "VICTORY_FRAMES_MOST",
            "VICTORY_SWEEP_EVERY_MS",
            "VICTORY_SWEEP_PRESSED_MS",
            "VICTORY_KEEP_SHOWN",
            "VICTORY_BVH_BUILDER",
            "VICTORY_BVH_HARDWARE",
            "VICTORY_AMBIENT",
            "VICTORY_AMBIENT_RT",
        ] {
            assert!(vars.contains(&var), "{var}");
        }
        assert_eq!(FOLDERS.len(), 4);
        assert_eq!(FOLDERS[0].0, "GRAPHICS");
        assert_eq!(FOLDERS[PERFORMANCE].0, "PERFORMANCE");
        assert_eq!(FOLDERS[2].0, "LIGHTING AND RT");
        assert_eq!(FOLDERS[3].0, "SHADOWS AND LOD");
    }

    /// The pad's LB+RB+Start opens the performance page, the first setting
    /// picked; the same chord closes it.
    #[test]
    fn the_pad_chord_opens_and_closes_the_performance_page() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, _file) = temp_settings("dolores-performance-page.txt");
        let mut m = menu();
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_PERF_PAGE]);
        m.frame();
        assert!(Menu::open());
        assert_eq!((m.page, m.at), (Some(PERFORMANCE), 1));
        keys().lock().unwrap_or_else(|e| e.into_inner()).extend([VK_PERF_PAGE]);
        m.frame();
        assert!(!Menu::open());
    }

    /// The rows the runtime can change at once are marked LIVE.
    #[test]
    fn the_safe_runtime_rows_are_live() {
        let live: Vec<&str> = ITEMS.iter().filter(|i| i.live).map(|i| i.var).collect();
        assert_eq!(
            live,
            [
                "VICTORY_PANEL",
                "VICTORY_FRAMEGEN_PAUSED",
                "VICTORY_LATE_MOST",
                "VICTORY_FRAMES_MOST",
                "VICTORY_SWEEP_EVERY_MS",
                "VICTORY_SWEEP_PRESSED_MS",
                "VICTORY_KEEP_SHOWN",
                "VICTORY_AMBIENT",
                "VICTORY_AMBIENT_RT",
            ]
        );
    }

    /// A preset moves the rows it names; the pad's chord steps through them
    /// and saves the pick at once.
    #[test]
    fn a_preset_sets_its_rows_and_the_pad_steps_them() {
        let _env = ENV.lock().unwrap_or_else(|e| e.into_inner());
        let (_dir, file) = temp_settings("dolores-presets.txt");
        let mut m = menu();
        let preset = ITEMS.iter().position(|i| i.var == "VICTORY_PERF_PRESET").unwrap();
        let lates = ITEMS.iter().position(|i| i.var == "VICTORY_LATE_MOST").unwrap();
        let lod = ITEMS.iter().position(|i| i.var == "VICTORY_LOD_SCALE").unwrap();
        let grass = ITEMS.iter().position(|i| i.var == "VICTORY_GRASS_SHADOWS").unwrap();
        m.values[preset] = "performance".to_owned();
        m.apply_preset("performance");
        assert_eq!(m.values[lates], "384");
        assert_eq!(m.values[lod], "0.25");
        assert_eq!(m.values[grass], "0");
        m.values[preset] = "balanced".to_owned();
        m.apply_preset("balanced");
        assert_eq!(m.values[lates], "512");
        assert_eq!(m.values[lod], "0.35");
        assert_eq!(m.values[ITEMS.iter().position(|i| i.var == "VICTORY_KEEP_SHOWN").unwrap()], "2");
        assert_eq!(m.values[ITEMS.iter().position(|i| i.var == "VICTORY_FRAMES_MOST").unwrap()], "2");
        // LB+RB+D-pad Down from BALANCED (in the row's own order).
        m.values[preset] = "balanced".to_owned();
        m.step_preset(1);
        assert_eq!(m.values[preset], "performance");
        assert_eq!(m.values[lates], "384");
        let text = std::fs::read_to_string(&file).expect("saved by the chord");
        assert!(text.contains("VICTORY_PERF_PRESET=performance"), "{text}");
        assert!(text.contains("VICTORY_LATE_MOST=384"), "{text}");
    }
}
