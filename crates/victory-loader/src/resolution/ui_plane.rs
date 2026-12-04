//! Keep the title's interface at its native 3840x2160 layout on a separate
//! present plane when outputting 1920x1080 or 1280x720 on Series X. The GPU
//! compositor downsamples the 4K UI plane onto the lower-resolution scene so
//! subtitles, credits, HUD elements, and pause menus keep 4K proportions.
//! Adapted from avatarmanz/VIctory-7900XTX PR #295 for 720p and extended to
//! 1080p.

use super::{OUTPUT, Site};
use std::ffi::OsStr;

/// The separate 3840x2160 interface plane requires an exact integer multiple
/// scale factor (2x for 1080p, 3x for 720p) and the split-display pool; at
/// 1440p the plane is downsampled by 1.5x, and at 4K it stays 1:1.
pub(super) fn supports(output: (u32, u32)) -> bool {
    matches!(output, (1920, 1080) | (1280, 720) | (2560, 1440) | (3840, 2160))
}

/// Enabled for `(1920, 1080)`, `(2560, 1440)` and `(3840, 2160)` whenever the
/// two-plane compositor is active unless `VICTORY_UI_PLANE=0`; for
/// `(1280, 720)` when `VICTORY_UI_PLANE=1` or `VICTORY_UI_PLANE_720=1`.
pub(super) fn requested(
    output: (u32, u32),
    ui_plane: Option<&OsStr>,
    ui_plane_720: Option<&OsStr>,
    planes: Option<&OsStr>,
) -> bool {
    if !supports(output) || planes == Some(OsStr::new("0")) {
        return false;
    }
    let one = Some(OsStr::new("1"));
    let zero = Some(OsStr::new("0"));
    match output {
        (1920, 1080) | (2560, 1440) | (3840, 2160) => ui_plane != zero,
        (1280, 720) => ui_plane == one || ui_plane_720 == one,
        _ => false,
    }
}

// Series X initializes a 64 MiB display pool for a single plane, while
// Series S uses 82 MiB for split scene + 3840x2160 UI planes (+0x247ad45).
const SINGLE_POOL: [u8; 4] = (64u32 << 20).to_le_bytes();
pub(super) const SPLIT_POOL: [u8; 4] = (82u32 << 20).to_le_bytes();
pub(super) const POOL: Site = Site {
    at: 0x247ad4b,
    what: "separate interface plane display pool",
    bytes: &SINGLE_POOL,
};

/// Patch bytes for `OUTPUT` setting `resolutionFullscreen = w x h`,
/// `uiResolution = 3840 x 2160`, and `uiOverlay = true`.
pub(super) fn output_code(width: u32, height: u32) -> Option<Vec<u8>> {
    // Both 1920x1080 (2x) and 1280x720 (3x) derive packed 3840x2160 with one
    // 4-byte `lea rdx, ...`.
    let scale_op: &[u8] = match (width, height) {
        (1920, 1080) => &[0x48, 0x8d, 0x14, 0x00], // lea rdx, [rax + rax]   -> 3840x2160
        (1280, 720) => &[0x48, 0x8d, 0x14, 0x40],  // lea rdx, [rax + 2*rax] -> 3840x2160
        _ => return None,
    };
    let mut prefix = vec![0x48, 0x8d, 0x8e]; // lea rcx, [rsi + uiOverlay(0x1e8)]
    prefix.extend(0x1e8u32.to_le_bytes());
    prefix.extend([0x48, 0xb8]); // mov rax, packed (width | (height << 32))
    prefix.extend(width.to_le_bytes());
    prefix.extend(height.to_le_bytes());
    prefix.extend([0x48, 0x89, 0x41, 0x1c]); // resolutionFullscreen (+0x204) = rax
    prefix.extend(scale_op); // rdx = 3840x2160
    prefix.extend([0x48, 0x89, 0x51, 0x04]); // uiResolution (+0x1ec) = rdx
    prefix.extend([0xc6, 0x01, 0x01]); // uiOverlay (+0x1e8) = true
    prefix.extend([0x8b, 0x79, 0x20]); // mov edi, [rcx + 0x20] (output height)

    let mut code = OUTPUT.bytes.to_vec();
    debug_assert!(prefix.len() <= OUTPUT.bytes.len());
    code[..prefix.len()].copy_from_slice(&prefix);
    Some(code)
}

/// Patch bytes for `OUTPUT` setting only `resolutionFullscreen = w x h`: the
/// interface plane's size comes from [`DEFAULTS`] instead.
pub(super) fn plain_output_code(width: u32, height: u32) -> Vec<u8> {
    let mut prefix = vec![0x48, 0x8d, 0x8e]; // lea rcx, [rsi + uiOverlay(0x1e8)]
    prefix.extend(0x1e8u32.to_le_bytes());
    prefix.extend([0x48, 0xb8]); // mov rax, packed (width | (height << 32))
    prefix.extend(width.to_le_bytes());
    prefix.extend(height.to_le_bytes());
    prefix.extend([0x48, 0x89, 0x41, 0x1c]); // resolutionFullscreen (+0x204) = rax
    prefix.extend([0x8b, 0x79, 0x20]); // mov edi, [rcx + 0x20] (output height)

    let mut code = OUTPUT.bytes.to_vec();
    debug_assert!(prefix.len() <= 35);
    code[..prefix.len()].copy_from_slice(&prefix);
    // The stock tail's `call`s and `je` are relative: keep it at its offset.
    code[prefix.len()..35].fill(0x90);
    code
}

/// The settings' defaults, +0x5b37a20: `mov rax, 1080 << 32 | 1920 ; mov
/// [rcx+204h], rax ; ret`.
///
/// The title lays its interface out one to one on a 3840x2160 canvas: drawn
/// on the screen at 2560x1440 it is half again too large. Its settings have
/// an interface plane of its own (`video/uiOverlay`, `video/uiResolution` at
/// +0x1e8/+0x1ec/+0x1f0), made beside the back buffers by +0x5eb2590 and
/// presented as a second plane (as on Series S). Its settings file does not
/// set them for the device: they are its defaults'.
pub(super) const DEFAULTS: Site = Site {
    at: 0x5b37a20,
    what: "the settings' defaults (interface plane)",
    bytes: &[
        0x48, 0xb8, 0x80, 0x07, 0x00, 0x00, 0x38, 0x04, 0x00,
        0x00, // mov rax, 1080 << 32 | 1920
        0x48, 0x89, 0x81, 0x04, 0x02, 0x00, 0x00, // mov [rcx+204h], rax
        0xc3, // ret
    ],
};

/// +0x247ad45 in +0x247ad10: the back buffers' pool, `mov eax, 82 MB ; mov
/// ecx, 64 MB` (and `cmovne rcx, rax` on Series S). The interface planes
/// are made in it too (+0x5eb2590, first).
pub(super) const POOL_SIZE: Site = Site {
    at: 0x247ad4a,
    what: "the back buffers' pool size",
    bytes: &[0xb9, 0x00, 0x00, 0x00, 0x04], // mov ecx, 4000000h
};

/// A plane of `width` x `height` four-byte texels, in whole 64 KiB pages.
fn plane_bytes(width: u32, height: u32) -> u64 {
    (u64::from(width) * u64::from(height) * 4).div_ceil(0x10000) * 0x10000
}

/// The pool for two back buffers of `output` and two interface planes of
/// `plane` (triple buffering off, as the settings have it), 16 MiB to spare,
/// in 16 MiB steps; never below the title's own 64 MiB.
pub(super) fn pool_size(output: (u32, u32), plane: (u32, u32)) -> u32 {
    let need = 2 * plane_bytes(output.0, output.1) + 2 * plane_bytes(plane.0, plane.1) + (16 << 20);
    (need.div_ceil(16 << 20) * (16 << 20)).max(64 << 20) as u32
}

/// What goes at [`POOL_SIZE`]: `mov ecx, size`.
pub(super) fn pool_size_code(size: u32) -> Vec<u8> {
    let mut c = vec![0xb9];
    c.extend(size.to_le_bytes());
    c
}

/// The defaults with an interface plane: the title's two stores, then
/// `uiResolution` and `uiOverlay` (rcx: the settings). Run from a page of
/// our own ([`defaults_code`] jumps to it).
pub(super) fn defaults_stub(width: u32, height: u32) -> Vec<u8> {
    let mut c = DEFAULTS.bytes[..17].to_vec(); // the title's default size stored
    c.extend([0x48, 0xb8]); // mov rax, height << 32 | width
    c.extend((u64::from(height) << 32 | u64::from(width)).to_le_bytes());
    c.extend([0x48, 0x89, 0x81, 0xec, 0x01, 0x00, 0x00]); // mov [rcx+1ech], rax
    c.extend([0xc6, 0x81, 0xe8, 0x01, 0x00, 0x00, 0x01]); // mov byte [rcx+1e8h], 1
    c.push(0xc3);
    c
}

/// What goes at [`DEFAULTS`]: `mov rax, stub ; jmp rax`, the rest `int3`.
pub(super) fn defaults_code(stub: u64) -> Vec<u8> {
    let mut c = vec![0x48, 0xb8];
    c.extend(stub.to_le_bytes());
    c.extend([0xff, 0xe0]);
    c.resize(DEFAULTS.bytes.len(), 0xcc);
    c
}

/// A page of our own, read and run only, holding `code`; kept for the run.
#[cfg(windows)]
pub(super) fn code_page(code: &[u8]) -> Option<u64> {
    use windows_sys::Win32::System::Diagnostics::Debug::FlushInstructionCache;
    use windows_sys::Win32::System::Memory::{
        MEM_COMMIT, MEM_RESERVE, PAGE_EXECUTE_READ, PAGE_READWRITE, VirtualAlloc, VirtualProtect,
    };
    use windows_sys::Win32::System::Threading::GetCurrentProcess;
    // SAFETY: a fresh page of our own; written, then made read-and-run.
    unsafe {
        let page = VirtualAlloc(
            std::ptr::null(),
            0x1000,
            MEM_COMMIT | MEM_RESERVE,
            PAGE_READWRITE,
        );
        if page.is_null() || code.len() > 0x1000 {
            return None;
        }
        std::ptr::copy_nonoverlapping(code.as_ptr(), page.cast::<u8>(), code.len());
        let mut old = 0;
        if VirtualProtect(page, 0x1000, PAGE_EXECUTE_READ, &mut old) == 0 {
            return None;
        }
        FlushInstructionCache(GetCurrentProcess(), page, 0x1000);
        Some(page as u64)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_rules_for_supported_outputs() {
        let on = Some(OsStr::new("1"));
        let off = Some(OsStr::new("0"));
        // 1080p and 1440p default on when compositor is enabled, opt-out via
        // VICTORY_UI_PLANE=0 or VICTORY_PLANES=0.
        for output in [(1920, 1080), (2560, 1440)] {
            assert!(requested(output, None, None, None));
            assert!(requested(output, on, None, on));
            assert!(!requested(output, off, None, None));
            assert!(!requested(output, on, None, off));
        }

        // 720p stays opt-in via VICTORY_UI_PLANE=1 or VICTORY_UI_PLANE_720=1.
        assert!(!requested((1280, 720), None, None, None));
        assert!(requested((1280, 720), None, on, None));
        assert!(requested((1280, 720), on, None, None));
        assert!(!requested((1280, 720), on, on, off));

        // Unsupported sizes stay false.
        assert!(!requested((3840, 2160), on, on, on));
        assert!(!requested((1664, 936), on, on, on));
    }

    #[test]
    fn generates_exact_patches_for_supported_outputs() {
        for (w, h, scale_byte) in [(1920, 1080, 0x00u8), (1280, 720, 0x40u8)] {
            let code = output_code(w, h).expect("supported mode");
            let packed = u64::from_le_bytes(code[9..17].try_into().unwrap());
            assert_eq!((packed as u32, (packed >> 32) as u32), (w, h));
            assert_eq!(code[21..25], [0x48, 0x8d, 0x14, scale_byte]);
            let factor = if scale_byte == 0x00 { 2 } else { 3 };
            let ui = packed * factor;
            assert_eq!((ui as u32, (ui >> 32) as u32), (3840, 2160));
            assert_eq!(code.len(), OUTPUT.bytes.len());
            assert_eq!(code[35..], OUTPUT.bytes[35..]);
        }
        assert!(output_code(2560, 1440).is_none());
        assert_eq!(u32::from_le_bytes(SPLIT_POOL) - u32::from_le_bytes(SINGLE_POOL), 18 << 20);
    }

    #[test]
    fn the_interface_plane_codes() {
        // The defaults are the title's: 1920x1080 stored at +204h, then ret.
        assert_eq!(DEFAULTS.bytes[2..10], (1080u64 << 32 | 1920).to_le_bytes());
        assert_eq!(
            DEFAULTS.bytes[10..17],
            [0x48, 0x89, 0x81, 0x04, 0x02, 0x00, 0x00]
        );
        let stub = defaults_stub(3840, 2160);
        assert_eq!(
            stub[..17],
            DEFAULTS.bytes[..17],
            "the title's own store first"
        );
        assert_eq!(stub[17..19], [0x48, 0xb8]);
        assert_eq!(stub[19..27], (2160u64 << 32 | 3840).to_le_bytes());
        assert_eq!(stub[27..34], [0x48, 0x89, 0x81, 0xec, 0x01, 0x00, 0x00]);
        assert_eq!(stub[34..41], [0xc6, 0x81, 0xe8, 0x01, 0x00, 0x00, 0x01]);
        assert_eq!(stub[41..], [0xc3]);
        let jump = defaults_code(0x1122_3344_5566_7788);
        assert_eq!(jump.len(), DEFAULTS.bytes.len());
        assert_eq!(jump[..2], [0x48, 0xb8]);
        assert_eq!(jump[2..10], 0x1122_3344_5566_7788u64.to_le_bytes());
        assert_eq!(jump[10..12], [0xff, 0xe0], "jmp rax");
        assert!(jump[12..].iter().all(|&b| b == 0xcc));
        // The pool: the title's own 64 MiB is what is replaced.
        assert_eq!(POOL_SIZE.bytes, pool_size_code(64 << 20));
        assert_eq!(
            pool_size((3840, 2160), (0, 0)) >> 20,
            80,
            "never below the scene's need"
        );
        // 1440p scene, 4K interface: 2 x 14.06 MiB + 2 x 31.69 MiB + 16 MiB -> 112 MiB.
        assert_eq!(pool_size((2560, 1440), (3840, 2160)), 112 << 20);
        assert_eq!(pool_size((1280, 720), (1280, 720)), 64 << 20);
        // The plain output code sets the output size and leaves the stock tail.
        let code = plain_output_code(2560, 1440);
        assert_eq!(code.len(), OUTPUT.bytes.len());
        assert_eq!(code[..7], [0x48, 0x8d, 0x8e, 0xe8, 0x01, 0x00, 0x00]);
        assert_eq!(code[7..9], [0x48, 0xb8]);
        assert_eq!(code[9..17], (1440u64 << 32 | 2560).to_le_bytes());
        assert_eq!(code[17..21], [0x48, 0x89, 0x41, 0x1c]);
        assert_eq!(code[21..24], [0x8b, 0x79, 0x20]);
        assert!(code[24..35].iter().all(|&b| b == 0x90));
        assert_eq!(code[35..], OUTPUT.bytes[35..]);
    }
}
