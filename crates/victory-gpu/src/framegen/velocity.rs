//! Frame generation's inputs where the title asks for no upscale. On the
//! Xbox Series X profile it draws the world smaller and lays it on its
//! output frame itself, so no FidelityFX upscale brings depth and motion
//! (`external::frame_generation_inputs`). Its velocity pass has them, as on
//! Series S, where that pass's targets are the very depth and motion its
//! upscale is given:
//!
//! - the motion vectors: the pass's target, R16G16 float at the render
//!   size, in render pixels;
//! - the depth: the pass's depth target, inverted, 32-bit float;
//! - its constants: the view rotation, the projection with the frame's
//!   jitter and its depth mapping, the inverse rotation and the position
//!   (as `camera` reads them). The jitter is (-P20 * width / 2,
//!   P21 * height / 2) of that projection, and near and far planes and the
//!   field of view are the projection's (far first, as with inverted
//!   depth).
//!
//! The pass's targets are read at the present, as an upscale's are: the
//! title writes its motion and depth once more later in the frame, and what
//! is there at the present is what its temporal pass reads.
//!
//! The HUD: the title draws it into an output-size texture of its own and
//! lays that on the frame in one fullscreen draw ([`HUD_DRAW`]). Once it
//! has drawn its world, the frame is copied just before that draw and given
//! to frame generation as its HUD-less colour: it makes its frames from the
//! scene and takes the HUD from the real frame where the two differ, so the
//! HUD is not smeared.
//!
//! On Series S none of this runs: the title makes an upscaler at boot,
//! before it draws its world (`external::upscaler_made`), and its upscales
//! stay frame generation's inputs. Nor does it while frame generation is
//! paused.
//!
//! Ported from VIctory-BigCheese (velocity.rs, camera.rs).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Once};
use std::time::Instant;

use windows::Win32::Graphics::Direct3D12::{
    D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT, D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_FLAG_NONE, D3D12_RESOURCE_STATES, D3D12_TEXTURE_LAYOUT_UNKNOWN, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_D32_FLOAT, DXGI_FORMAT_D32_FLOAT_S8X24_UINT, DXGI_FORMAT_R16G16_FLOAT,
    DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS, DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_R32G8X24_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
};

use super::{HOST_NON_PIXEL_SHADER_RESOURCE, Inputs};
use crate::external::FrameInputs;
use crate::host::{HostList, transition};
use crate::object::This;
use crate::resource::HostTexture;

/// The title's velocity pass (1.0.2.1), by both its shaders.
pub(crate) const VELOCITY_PASS: [&str; 2] = ["4adcfeaa24ae6450", "9ab96b7a002d6ac8"];
/// The title's draw that lays its HUD on the frame, by both its shaders.
pub(crate) const HUD_DRAW: [&str; 2] = ["0602c2384acbb3b2", "a78d088fa55aa495"];

/// The velocity pass's constants.
const BUFFER_SIZE: u32 = 480;
/// FidelityFX's creation flags for inverted and infinite depth.
const DEPTH_INVERTED: u32 = 1 << 3;
const DEPTH_INFINITE: u32 = 1 << 4;
/// FidelityFX's 2D texture, its formats and usages, as the title describes
/// these textures to its Series S upscale.
const TEXTURE_2D: u32 = 2;
const FFX_R16G16_FLOAT: u32 = 18;
const FFX_R32_FLOAT: u32 = 28;
const FFX_R8G8B8A8_UNORM: u32 = 10;
const USAGE_READ_ONLY: u32 = 0;
const USAGE_UAV: u32 = 2;
/// The host formats a 32-bit depth texture's copy can have.
const DEPTH_FORMATS: [DXGI_FORMAT; 6] = [
    DXGI_FORMAT_R32G8X24_TYPELESS,
    DXGI_FORMAT_D32_FLOAT_S8X24_UINT,
    DXGI_FORMAT_R32_FLOAT_X8X24_TYPELESS,
    DXGI_FORMAT_R32_TYPELESS,
    DXGI_FORMAT_D32_FLOAT,
    DXGI_FORMAT_R32_FLOAT,
];

/// What the velocity pass's projection says of its frame, in FidelityFX's
/// terms.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Projection {
    render: [u32; 2],
    /// The jitter in render pixels.
    jitter: [f32; 2],
    /// Far, near, vertical field of view, metres per unit (0: FidelityFX's
    /// own): the order the title gives them its upscale in.
    camera: [f32; 4],
    flags: u32,
}

impl Projection {
    /// From the projection at words 16 to 31 (row vectors: P20 and P21 the
    /// jitter in clip space, P22 and P32 the depth mapping, P23 -1) and the
    /// pass's viewport. Inverted depth only, as the title draws.
    fn decode(words: &[f32; 52], viewport: [f32; 2]) -> Option<Self> {
        let p = |row: usize, column: usize| words[16 + row * 4 + column];
        if !words[16..32].iter().all(|x| x.is_finite())
            || !viewport.iter().all(|&x| (1.0..=16384.0).contains(&x) && x.fract() == 0.0)
            || p(0, 0) <= 0.0
            || p(1, 1) <= 0.0
            || p(2, 3) != -1.0
            || p(3, 3) != 0.0
            || p(3, 2) <= 0.0
            || !(0.0..1.0).contains(&p(2, 2))
        {
            return None;
        }
        let [width, height] = viewport;
        // Clip z is z * P22 + P32 over -z: 1 at the near plane, 0 at the
        // far one (none when P22 is 0).
        let near = p(3, 2) / (1.0 + p(2, 2));
        let (far, flags) = if p(2, 2) > 0.0 {
            (p(3, 2) / p(2, 2), DEPTH_INVERTED)
        } else {
            (f32::MAX, DEPTH_INVERTED | DEPTH_INFINITE)
        };
        Some(Self {
            render: [width as u32, height as u32],
            jitter: [-p(2, 0) * width * 0.5, p(2, 1) * height * 0.5],
            camera: [far, near, 2.0 * (1.0 / p(1, 1)).atan(), 0.0],
            flags,
        })
    }
}

#[derive(Clone, Copy)]
enum Kind {
    Motion,
    Depth,
}

/// The FidelityFX description of `copy` as frame generation reads it, as
/// the title describes the same textures to its Series S upscale: none for
/// another format, or one smaller than `render`.
fn describe(copy: &HostTexture, kind: Kind, render: [u32; 2]) -> Option<[u32; 8]> {
    // SAFETY: a live texture.
    let desc = unsafe { copy.texture.GetDesc() };
    let (width, height) = (u32::try_from(desc.Width).ok()?, desc.Height);
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D || width < render[0] || height < render[1] {
        return None;
    }
    let (format, usage) = match kind {
        Kind::Motion if desc.Format == DXGI_FORMAT_R16G16_FLOAT => (FFX_R16G16_FLOAT, USAGE_UAV),
        Kind::Depth if DEPTH_FORMATS.contains(&desc.Format) => (FFX_R32_FLOAT, USAGE_READ_ONLY),
        _ => return None,
    };
    Some([TEXTURE_2D, format, width, height, 1, 1, 0, usage])
}

/// Whether frame generation takes the title's velocity pass and HUD draw:
/// it is on, and the title made no upscaler.
pub(crate) fn wanted() -> bool {
    super::enabled() && !crate::external::title_made_an_upscaler()
}

/// Whether the title's velocity pass is read now: [`wanted`], and frame
/// generation not paused (F7; the launchers start it paused).
pub(crate) fn active() -> bool {
    wanted() && !super::paused()
}

/// Whether a velocity pass ever gave frame generation its inputs (for the
/// warning when neither it nor an upscale comes).
pub(crate) fn seen() -> bool {
    SEEN.load(Ordering::Relaxed)
}

/// What the last submitted velocity pass gives the next present.
static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);
/// A velocity pass gave frame generation its inputs: the title draws its
/// world (on Series S never, its upscaler comes first).
static SEEN: AtomicBool = AtomicBool::new(false);

fn warn_once(once: &Once, why: impl FnOnce() -> String) {
    once.call_once(|| tracing::warn!("FidelityFX frame generation: {}; no frames from the velocity pass", why()));
}

/// At the velocity pass recorded into `list`: its constants (`size` bytes
/// at `address`), its viewport, its motion target and its depth target
/// feed frame generation at the next present, once the list is submitted.
pub(crate) fn record(list: &HostList, address: u64, size: u32, viewport: [f32; 2], motion: This, depth: This) {
    static SIZE: Once = Once::new();
    static PROJECTION: Once = Once::new();
    static FORMATS: Once = Once::new();
    if size != BUFFER_SIZE {
        warn_once(&SIZE, || format!("the velocity pass's constants are {size} bytes, not {BUFFER_SIZE}"));
        return;
    }
    let mut bytes = [0; 52 * 4];
    if !crate::host::read_into(address as *const u8, &mut bytes) {
        return;
    }
    let chunks = bytes.as_chunks::<4>().0;
    let words: [f32; 52] = std::array::from_fn(|i| f32::from_le_bytes(chunks[i]));
    let Some(projection) = Projection::decode(&words, viewport) else {
        warn_once(&PROJECTION, || format!("the velocity pass's projection {:?} at {viewport:?} is not the inverted-depth one known", &words[16..32]));
        return;
    };
    let (Some(motion), Some(depth)) = (crate::resource::host_copy(motion), crate::resource::host_copy(depth)) else {
        return;
    };
    let (Some(motion_desc), Some(depth_desc)) = (
        describe(&motion, Kind::Motion, projection.render),
        describe(&depth, Kind::Depth, projection.render),
    ) else {
        warn_once(&FORMATS, || {
            // SAFETY: live textures.
            let (m, d) = unsafe { (motion.texture.GetDesc(), depth.texture.GetDesc()) };
            format!(
                "the velocity pass's motion target ({}x{} format {}) or depth ({}x{} format {}) is not R16G16 float and 32-bit depth of at least {:?}",
                m.Width, m.Height, m.Format.0, d.Width, d.Height, d.Format.0, projection.render
            )
        });
        return;
    };
    let inputs = Inputs {
        depth,
        motion,
        frame: FrameInputs {
            render: projection.render,
            jitter: projection.jitter,
            motion_scale: [1.0, 1.0],
            frame_time_ms: 0.0,
            reset: false,
            camera: projection.camera,
            flags: projection.flags,
            depth_desc,
            motion_desc,
        },
    };
    SEEN.store(true, Ordering::Relaxed);
    note_recorded();
    list.defer_host(move || {
        *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(inputs.clone());
    });
}

/// When the last velocity pass was recorded, for the input-age diagnostic.
static RECORDED_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// At an upscale/pass recorded into `list`: remember when, so the present can
/// say how old its inputs are (a present should use its own frame's pass).
pub(crate) fn note_recorded() {
    *RECORDED_AT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
}

/// Milliseconds since the last recorded velocity pass, at a present.
pub(crate) fn input_age_ms() -> Option<f32> {
    RECORDED_AT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .map(|at| at.elapsed().as_secs_f32() * 1000.0)
}

/// At a present: the last submitted velocity pass's inputs (taken), with
/// the time since the last present that had them as the frame's.
pub(crate) fn take() -> Option<Inputs> {
    static LAST: Mutex<Option<Instant>> = Mutex::new(None);
    let mut inputs = SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).take()?;
    let now = Instant::now();
    let last = LAST.lock().unwrap_or_else(|e| e.into_inner()).replace(now);
    inputs.frame.frame_time_ms = last.map_or(1000.0 / 30.0, |at| (now - at).as_secs_f32() * 1000.0);
    Some(inputs)
}

/// The frame the title drew before its HUD: filled in the title's list just
/// before its HUD draw, and read by the proxy's Present, where frame
/// generation runs on the same queue. One texture does: presents go in line
/// with the submissions (`queue::behind`), so the Present that reads it has
/// sent its work before the next frame's lists that fill it again.
static HUDLESS: Mutex<Option<Arc<HostTexture>>> = Mutex::new(None);
/// A HUD-less frame was submitted since the last present.
static HUDLESS_SUBMITTED: AtomicBool = AtomicBool::new(false);

/// Whether the title's HUD draw is to be preceded by a copy of its frame:
/// the velocity pass is read ([`active`]) and the title has drawn one, so
/// not before its first frame of the world (it lays the HUD on its boot
/// screens and menus as well).
pub(crate) fn hudless_wanted() -> bool {
    active() && SEEN.load(Ordering::Relaxed)
}

/// Before the title's HUD draw into `target`, recorded into `list`: the
/// frame copied as it is without the HUD, for the next present.
pub(crate) fn copy_hudless(list: &HostList, target: This) {
    const COPY_SOURCE: u32 = 0x800;
    const COPY_DEST: u32 = 0x400;
    static FORMAT: Once = Once::new();
    let Some(source) = crate::resource::host_copy(target) else { return };
    // SAFETY: a live texture.
    let desc = unsafe { source.texture.GetDesc() };
    // The proxy swap chain is RGBA8 (`Presentation::create`), and a
    // HUD-less colour has its format.
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM
        || desc.MipLevels != 1
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        FORMAT.call_once(|| {
            tracing::warn!(
                format = desc.Format.0,
                width = desc.Width,
                height = desc.Height,
                "FidelityFX frame generation: the title's HUD is drawn on a frame that is not plain RGBA8; its frames interpolate the HUD"
            );
        });
        return;
    }
    let Some(hudless) = hudless_texture(&desc) else { return };
    crate::list::ensure_state(list, target, COPY_SOURCE);
    // SAFETY: an open list; both textures are live, the list's states
    // hold them.
    unsafe {
        if let Some(barrier) = list.move_texture(&hudless, COPY_DEST) {
            list.list.ResourceBarrier(&[barrier]);
        }
        list.list.CopyResource(&hudless.texture, &source.texture);
        if let Some(barrier) = list.move_texture(&hudless, HOST_NON_PIXEL_SHADER_RESOURCE) {
            list.list.ResourceBarrier(&[barrier]);
        }
    }
    list.keep(&hudless.texture);
    list.defer_host(|| HUDLESS_SUBMITTED.store(true, Ordering::Release));
}

/// Before the runtime composites the title's interface plane onto the output
/// frame (and before the F3 panel is drawn on it), recorded into `list`: the
/// scene alone copied as the HUD-less colour, for the next present. The
/// generator makes its frames from this and takes the interface from the
/// real frame, so the HUD, menus and the panel stay crisp.
pub(crate) fn copy_hudless_scene(
    list: &HostList,
    source: &ID3D12Resource,
    source_state: u32,
) -> Option<()> {
    const COPY_SOURCE: u32 = 0x800;
    const COPY_DEST: u32 = 0x400;
    static FORMAT: Once = Once::new();
    // SAFETY: a live texture.
    let desc = unsafe { source.GetDesc() };
    if desc.Dimension != D3D12_RESOURCE_DIMENSION_TEXTURE2D
        || desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM
        || desc.MipLevels != 1
        || desc.DepthOrArraySize != 1
        || desc.SampleDesc.Count != 1
    {
        FORMAT.call_once(|| {
            tracing::warn!(
                format = desc.Format.0,
                width = desc.Width,
                height = desc.Height,
                "FidelityFX frame generation: the scene frame is not plain RGBA8; its frames interpolate the interface"
            );
        });
        return None;
    }
    let hudless = hudless_texture(&desc)?;
    let mut barriers = Vec::with_capacity(3);
    if source_state != COPY_SOURCE {
        barriers.push(transition(
            source,
            D3D12_RESOURCE_STATES(source_state as i32),
            D3D12_RESOURCE_STATES(COPY_SOURCE as i32),
        ));
    }
    if let Some(barrier) = list.move_texture(&hudless, COPY_DEST) {
        barriers.push(barrier);
    }
    if !barriers.is_empty() {
        // SAFETY: an open list and a live source texture.
        unsafe { list.list.ResourceBarrier(&barriers) };
    }
    // SAFETY: an open list; both textures are live and held by this list.
    unsafe { list.list.CopyResource(&hudless.texture, source) };
    let mut after = Vec::with_capacity(2);
    if let Some(barrier) = list.move_texture(&hudless, HOST_NON_PIXEL_SHADER_RESOURCE) {
        after.push(barrier);
    }
    if source_state != COPY_SOURCE {
        after.push(transition(
            source,
            D3D12_RESOURCE_STATES(COPY_SOURCE as i32),
            D3D12_RESOURCE_STATES(source_state as i32),
        ));
    }
    if !after.is_empty() {
        // SAFETY: as above; the source goes back to how the caller had it.
        unsafe { list.list.ResourceBarrier(&after) };
    }
    list.keep(source);
    list.keep(&hudless.texture);
    // Taken by `prepare` on this same list, right after this call.
    HUDLESS_SUBMITTED.store(true, Ordering::Release);
    Some(())
}

/// At a present: the HUD-less frame, if one was submitted since the last.
pub(crate) fn take_hudless() -> Option<Arc<HostTexture>> {
    if !HUDLESS_SUBMITTED.swap(false, Ordering::AcqRel) {
        return None;
    }
    HUDLESS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The HUD-less frame held for the next present (the `VICTORY_FG_MARK` bar is
/// stamped into it too, on a grey pad: the proxy's UI extraction then takes
/// every bit from the real frame, so a generated frame carries the number of
/// its own present, not bits left in its output slot).
pub(crate) fn hudless_held() -> Option<Arc<HostTexture>> {
    HUDLESS.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// The FidelityFX description of the HUD-less texture `texture`.
pub(crate) fn hudless_description(texture: &HostTexture) -> [u32; 8] {
    // SAFETY: a live texture.
    let desc = unsafe { texture.texture.GetDesc() };
    [TEXTURE_2D, FFX_R8G8B8A8_UNORM, desc.Width as u32, desc.Height, 1, 1, 0, USAGE_READ_ONLY]
}

/// The HUD-less texture for frames like `desc`: the one made before, or a
/// new one for another size.
fn hudless_texture(desc: &D3D12_RESOURCE_DESC) -> Option<Arc<HostTexture>> {
    let mut held = HUDLESS.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(texture) = held.as_ref() {
        // SAFETY: a live texture.
        let have = unsafe { texture.texture.GetDesc() };
        if (have.Width, have.Height, have.Format) == (desc.Width, desc.Height, desc.Format) {
            return Some(texture.clone());
        }
    }
    let host = crate::host::host()?;
    let made_desc = D3D12_RESOURCE_DESC {
        Alignment: 0,
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: D3D12_RESOURCE_FLAG_NONE,
        ..*desc
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: a plain 2D texture description; the out pointer is ours.
    let made = unsafe {
        host.device.CreateCommittedResource(
            &heap,
            crate::host::not_resident(),
            &made_desc,
            D3D12_RESOURCE_STATES(HOST_NON_PIXEL_SHADER_RESOURCE as i32),
            None,
            &mut texture,
        )
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, width = desc.Width, height = desc.Height, "FidelityFX frame generation: no texture for the HUD-less colour; its frames interpolate the HUD");
    }
    let texture = texture?;
    let _ = crate::host::resident(&texture);
    tracing::info!(
        width = made_desc.Width,
        height = made_desc.Height,
        "FidelityFX frame generation: the frame before the title's HUD is its HUD-less colour"
    );
    let texture = HostTexture::own(texture, HOST_NON_PIXEL_SHADER_RESOURCE);
    *held = Some(texture.clone());
    Some(texture)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The constants of the Series X velocity pass of frame 1909 of probe
    /// run px1 (words 16 to 31: its projection).
    fn series_x() -> [f32; 52] {
        let mut words = [0.0; 52];
        words[16..32].copy_from_slice(&[
            1.6406251, 0.0, 0.0, 0.0,
            0.0, 2.916667, 0.0, 0.0,
            -0.0003830038, -0.0001940007, 0.000015000226, -1.0,
            0.0, 0.0, 0.15000226, 0.0,
        ]);
        words
    }

    #[test]
    fn reads_the_projection_off_the_velocity_constants() {
        let mut words = series_x();
        words[24] = 0.00041348898;
        words[25] = 0.00080688664;
        let p = Projection::decode(&words, [1280.0, 720.0]).unwrap();
        assert_eq!(p.render, [1280, 720]);
        assert!((p.jitter[0] - -0.26463294).abs() < 1e-5 && (p.jitter[1] - 0.29047918).abs() < 1e-5, "{:?}", p.jitter);
        let [far, near, fov, meters] = p.camera;
        assert!((far - 10000.0).abs() < 0.5 && (near - 0.15).abs() < 1e-5 && (fov - 0.66059464).abs() < 1e-5, "{:?}", p.camera);
        assert_eq!(meters, 0.0);
        assert_eq!(p.flags, DEPTH_INVERTED);
    }

    #[test]
    fn scales_the_jitter_with_the_series_x_render_size() {
        let p = Projection::decode(&series_x(), [2560.0, 1440.0]).unwrap();
        assert_eq!(p.render, [2560, 1440]);
        assert!((p.jitter[0] - 0.49024487).abs() < 1e-5 && (p.jitter[1] - -0.1396805).abs() < 1e-5, "{:?}", p.jitter);
    }

    #[test]
    fn takes_infinite_inverted_depth_and_refuses_the_rest() {
        let mut words = series_x();
        words[26] = 0.0;
        let p = Projection::decode(&words, [2560.0, 1440.0]).unwrap();
        assert_eq!(p.flags, DEPTH_INVERTED | DEPTH_INFINITE);
        assert_eq!(p.camera[0], f32::MAX);
        // Standard depth: P22 below 0 and P32 below 0.
        let mut standard = series_x();
        standard[26] = -1.000015;
        standard[30] = -0.15;
        assert!(Projection::decode(&standard, [2560.0, 1440.0]).is_none());
        // Not a perspective projection.
        let mut flat = series_x();
        flat[27] = 0.0;
        assert!(Projection::decode(&flat, [2560.0, 1440.0]).is_none());
        // A viewport that is no render size.
        assert!(Projection::decode(&series_x(), [0.0, 1440.0]).is_none());
        assert!(Projection::decode(&series_x(), [2560.5, 1440.0]).is_none());
        let mut nan = series_x();
        nan[24] = f32::NAN;
        assert!(Projection::decode(&nan, [2560.0, 1440.0]).is_none());
    }
}
