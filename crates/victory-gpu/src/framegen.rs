//! AMD FidelityFX frame generation for frames the title upscales
//! (`VICTORY_FIDELITYFX_FRAMEGEN=1` beside `VICTORY_FIDELITYFX_DIR`; off
//! without it). Ported from VIctory-BigCheese (f428d02b, 15a3e298,
//! 2523cdca, aad93a3d): FSR 3's generator only, which runs on cards
//! without FSR 4's (the RX 9000 machine-learning one is left out).
//!
//! The inputs are the title's upscale's: at each host upscale
//! (`external::record` through the HLE FidelityFX module) the depth and
//! motion vectors and the frame's constants are kept, and those of the last
//! submitted list feed the next present. The presenter's swap chain is then
//! AMD's frame generation proxy (`amd_fidelityfx_framegeneration_dx12.dll`),
//! which inserts the generated frames, or without the proxy
//! (`VICTORY_FIDELITYFX_FRAMEGEN_DIRECT=1`) the generator is dispatched into
//! the present's own list and both frames are shown by us on a plain swap
//! chain ([`Presentation::direct`]).
//!
//! F7 pauses it and starts it again (`VICTORY_FRAMEGEN_PAUSED=1`: it starts
//! paused). Presents are sent ahead as without it (`VICTORY_FRAMEGEN_AHEAD=0`:
//! every present with it waits for all the card's work first).
//! `VICTORY_FG_FENCE_WAIT=1`: the proxy's threads wait on fence events
//! instead of spinning (off: the SDK's pacing).
//!
//! shortcut: an RGBA8 swap chain only; no HUD-less colour, so the UI is
//! interpolated with the scene.

use std::ffi::{CStr, c_void};
use std::path::Path;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::HWND;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Graphics::Direct3D12::{
    D3D12_BOX, D3D12_HEAP_FLAG_NONE, D3D12_HEAP_PROPERTIES, D3D12_HEAP_TYPE_DEFAULT,
    D3D12_HEAP_TYPE_READBACK, D3D12_PLACED_SUBRESOURCE_FOOTPRINT, D3D12_RESOURCE_BARRIER,
    D3D12_RESOURCE_DESC, D3D12_RESOURCE_DIMENSION_BUFFER, D3D12_RESOURCE_DIMENSION_TEXTURE2D,
    D3D12_RESOURCE_STATE_COPY_DEST, D3D12_RESOURCE_STATE_COPY_SOURCE,
    D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE, D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE,
    D3D12_RESOURCE_STATES, D3D12_SUBRESOURCE_FOOTPRINT, D3D12_TEXTURE_COPY_LOCATION,
    D3D12_TEXTURE_COPY_LOCATION_0, D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
    D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX, D3D12_TEXTURE_LAYOUT_ROW_MAJOR, ID3D12CommandQueue,
    ID3D12Device, ID3D12GraphicsCommandList, ID3D12QueryHeap, ID3D12Resource,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_R8G8B8A8_TYPELESS, DXGI_FORMAT_R8G8B8A8_UNORM,
    DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_SWAP_CHAIN_DESC1, IDXGIFactory2, IDXGISwapChain2, IDXGISwapChain3, IDXGISwapChain4,
};
use windows::core::Interface;

use crate::host::HostList;
use crate::resource::HostTexture;

pub(crate) mod velocity;

mod slot;
pub(crate) use slot::Trigger;

const DLL: &str = "amd_fidelityfx_framegeneration_dx12.dll";
const OK: u32 = 0;
/// The SDK's `FFX_API_RETURN_ERROR_RUNTIME_ERROR`: a DLL without
/// `NO_SWAPCHAIN_CONTEXT_NOTIFY` fails the swap-chain ABI probe with it.
const RUNTIME_ERROR: u32 = 3;

// FidelityFX SDK v2.4.0: ffx_api.h, ffx_framegeneration.h,
// ffx_api_dx12.h, and dx12/ffx_api_framegeneration_dx12.h.
const BACKEND_DX12: u64 = 2;
const GET_VERSIONS: u64 = 4;
const OVERRIDE_VERSION: u64 = 5;
const PROVIDER_VERSION: u64 = 6;
const CREATE: u64 = 0x20001;
const CONFIGURE: u64 = 0x20002;
const DISPATCH: u64 = 0x20003;
const PREPARE: u64 = 0x2000c;
const VERSION: u64 = 0x2000e;
const SWAPCHAIN_CREATE: u64 = 0x30006;
const SWAPCHAIN_WAIT: u64 = 0x30007;
const SWAPCHAIN_VERSION: u64 = 0x3000b;
/// `FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_KEYVALUE_DX12`
/// (`FFX_API_MAKE_BACKEND_EFFECT_SUB_ID(DX12, FRAMEGENERATIONSWAPCHAIN, 0x08)`).
const SWAPCHAIN_KEY_VALUE: u64 = 0x30008;
/// `FFX_API_CONFIGURE_FG_SWAPCHAIN_KEY_FRAMEPACINGTUNING`.
const KEY_FRAME_PACING: u64 = 2;
/// `FFX_API_CONFIGURE_DESC_TYPE_FRAMEGENERATIONSWAPCHAIN_REGISTERUIRESOURCE_DX12`
/// and `FFX_FRAMEGENERATION_UI_COMPOSITION_FLAG_USE_PREMUL_ALPHA`.
const SWAPCHAIN_REGISTER_UI: u64 = 0x30002;
const UI_PREMULTIPLIED: u32 = 1 << 0;
/// `FFX_API_RESOURCE_STATE_PIXEL_COMPUTE_READ`.
const FFX_PIXEL_COMPUTE_READ: u32 = (1 << 3) | (1 << 2);
const RGBA8_UNORM: u32 = 10;
/// FidelityFX's 2D texture dimension.
const TEXTURE_2D: u32 = 2;
/// Display-resolution motion vectors, motion-vector jitter cancellation,
/// inverted depth, and infinite depth. The upscale HDR flag is separate.
const MOTION_DEPTH_FLAGS: u32 = 0b11110;
/// `FFX_API_CREATE_CONTEXT_DESC_TYPE_FRAMEGENERATION_NO_SWAPCHAIN`'s flag:
/// generate without a proxy swap chain (the direct path).
const NO_SWAPCHAIN_CONTEXT_NOTIFY: u32 = 1 << 3;
const DEBUG_PACING_LINES: u32 = 1 << 4;
/// Tear lines, reset indicators, debug view and pacing lines.
const DEBUG_FLAGS: u32 = 0b111 | DEBUG_PACING_LINES;
const FFX_USAGE_UAV: u32 = 1 << 1;
/// The FidelityFX resource state of compute reads, and the host's.
const FFX_COMPUTE_READ: u32 = 1 << 2;
const FFX_PIXEL_READ: u32 = 1 << 3;
const HOST_NON_PIXEL_SHADER_RESOURCE: u32 = 0x40;

#[repr(C)]
struct Header {
    kind: u64,
    next: *mut Header,
}

fn header(kind: u64) -> Header {
    Header {
        kind,
        next: null_mut(),
    }
}

#[repr(C)]
#[derive(Clone, Copy)]
struct Resource {
    resource: *mut c_void,
    description: [u32; 8],
    state: u32,
}

#[repr(C)]
struct BackendDx12 {
    header: Header,
    device: *mut c_void,
}

#[repr(C)]
struct Version {
    header: Header,
    version: u32,
}

#[repr(C)]
struct Versions {
    header: Header,
    effect: u64,
    device: *mut c_void,
    count: *mut u64,
    ids: *mut u64,
    names: *mut *const std::ffi::c_char,
}

#[repr(C)]
struct ProviderOverride {
    header: Header,
    id: u64,
}

#[repr(C)]
struct SwapchainDesc {
    header: Header,
    output: *mut *mut c_void,
    hwnd: HWND,
    desc: *const DXGI_SWAP_CHAIN_DESC1,
    fullscreen_desc: *const c_void,
    factory: *mut c_void,
    queue: *mut c_void,
}

#[repr(C)]
struct Create {
    header: Header,
    flags: u32,
    display: [u32; 2],
    max_render: [u32; 2],
    format: u32,
}

type Callback = unsafe extern "C" fn(*mut Generate, *mut c_void) -> u32;

#[repr(C)]
struct Configure {
    header: Header,
    swapchain: *mut c_void,
    present_callback: *const c_void,
    present_user: *mut c_void,
    generate_callback: Option<Callback>,
    generate_user: *mut c_void,
    enabled: bool,
    allow_async: bool,
    hudless: Resource,
    flags: u32,
    only_generated: bool,
    rect: [i32; 4],
    id: u64,
    draw_debug_pacing: bool,
    pad: [u8; 7],
}

#[repr(C)]
struct RegisterUi {
    header: Header,
    ui: Resource,
    flags: u32,
}

#[repr(C)]
struct KeyValue {
    header: Header,
    key: u64,
    value: u64,
    ptr: *mut c_void,
}

/// `FfxApiSwapchainFramePacingTuning` (SDK 2.4.0,
/// `ffx_framegeneration_api_types.h`).
#[repr(C)]
struct PacingTuning {
    safety_margin_ms: f32,
    variance_factor: f32,
    allow_hybrid_spin: bool,
    hybrid_spin_time: u32,
    allow_wait_for_single_object_on_fence: bool,
}

impl PacingTuning {
    /// The SDK's defaults (its threads spin for fence values and for the
    /// pacing target), or with fence waits: the threads that wait for the
    /// title's frames to finish on the card wait on the fence's event
    /// instead of spinning (under Wine each turn of that spin is a system
    /// call: about one core of the CPU went to it). The pacing itself
    /// still spins: the shown frames keep their timing.
    ///
    /// `VICTORY_FG_PACING_VARIANCE` (the SDK's 0.1) and
    /// `VICTORY_FG_PACING_MARGIN_MS` (0.1) change the pacing: the SDK spaces
    /// the generated frame from the real one by `average * 0.5 - variance *
    /// factor`; with a jittery present cadence the variance term swamps the
    /// average and the two are presented back to back.
    fn with_fence_waits(on: bool) -> Self {
        let number = |name: &str| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<f32>().ok())
                .filter(|v| v.is_finite() && (0.0..=100.0).contains(v))
        };
        let tuning = Self {
            safety_margin_ms: number("VICTORY_FG_PACING_MARGIN_MS").unwrap_or(0.1),
            variance_factor: number("VICTORY_FG_PACING_VARIANCE").unwrap_or(0.1),
            allow_hybrid_spin: false,
            hybrid_spin_time: 2,
            allow_wait_for_single_object_on_fence: on,
        };
        if on {
            tracing::info!(
                margin = tuning.safety_margin_ms,
                variance = tuning.variance_factor,
                "FidelityFX frame generation: frame pacing tuning"
            );
        }
        tuning
    }
}

/// Whether the proxy's threads wait on fence events instead of spinning
/// (`VICTORY_FG_FENCE_WAIT=1`; off by default until measured).
fn fence_waits() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_FENCE_WAIT").is_ok_and(|v| v.trim() == "1"))
}

/// `VICTORY_FG_LATENCY=<n>`: the proxy swap chain's maximum queued presents
/// (1-4). Without it the SDK's present queue can run 7-10 app frames deep at a
/// low frame rate, and the present callback's `currentBackBuffer` is that old:
/// the real frame then steps backwards by that much.
fn frame_latency() -> Option<u32> {
    static ON: OnceLock<Option<u32>> = OnceLock::new();
    *ON.get_or_init(|| {
        let n = std::env::var("VICTORY_FG_LATENCY")
            .ok()?
            .trim()
            .parse::<u32>()
            .ok()?;
        let n = n.clamp(1, 4);
        tracing::info!(
            n,
            "FidelityFX frame generation: swap chain frame latency (VICTORY_FG_LATENCY)"
        );
        Some(n)
    })
}

/// `VICTORY_FG_WAIT_LATENCY=1`: wait on the proxy swap chain's frame latency
/// object before writing a back buffer again (see [`Presentation::latency_event`]).
pub(crate) fn wait_latency() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_WAIT_LATENCY").is_ok_and(|v| v.trim() == "1"))
}

#[repr(C)]
struct Prepare {
    header: Header,
    id: u64,
    flags: u32,
    list: *mut c_void,
    render: [u32; 2],
    jitter: [f32; 2],
    scale: [f32; 2],
    time_ms: f32,
    reset: bool,
    camera: [f32; 4],
    depth: Resource,
    motion: Resource,
    camera_position: [f32; 3],
    camera_up: [f32; 3],
    camera_right: [f32; 3],
    camera_forward: [f32; 3],
}

#[repr(C)]
struct Present {
    header: Header,
    device: *mut c_void,
    list: *mut c_void,
    source: Resource,
    ui: Resource,
    output: Resource,
    generated: bool,
    frame_id: u64,
}

#[repr(C)]
struct Generate {
    header: Header,
    list: *mut c_void,
    color: Resource,
    output: [Resource; 4],
    count: u32,
    reset: bool,
    transfer: u32,
    luminance: [f32; 2],
    rect: [i32; 4],
    frame_id: u64,
}

#[repr(C)]
struct ProviderVersion {
    header: Header,
    id: u64,
    name: *const std::ffi::c_char,
}

const _: () = {
    use std::mem::offset_of;

    // These x64 offsets catch reordered fields even when the size is unchanged.
    assert!(size_of::<Resource>() == 48);
    assert!(offset_of!(Resource, description) == 8);
    assert!(offset_of!(Resource, state) == 40);
    assert!(size_of::<Versions>() == 56);
    assert!(offset_of!(Versions, count) == 32);
    assert!(offset_of!(Versions, ids) == 40);
    assert!(offset_of!(Versions, names) == 48);
    assert!(size_of::<ProviderOverride>() == 24);
    assert!(offset_of!(ProviderOverride, id) == 16);
    assert!(size_of::<SwapchainDesc>() == 64);
    assert!(offset_of!(SwapchainDesc, output) == 16);
    assert!(offset_of!(SwapchainDesc, desc) == 32);
    assert!(offset_of!(SwapchainDesc, queue) == 56);
    assert!(size_of::<Create>() == 40);
    assert!(offset_of!(Create, display) == 20);
    assert!(offset_of!(Create, max_render) == 28);
    assert!(size_of::<Configure>() == 152);
    // ffxConfigureDescFrameGenerationSwapChainKeyValueDX12 and
    // FfxApiSwapchainFramePacingTuning (C bools are a byte).
    assert!(offset_of!(KeyValue, key) == 16);
    assert!(offset_of!(KeyValue, ptr) == 32);
    assert!(size_of::<KeyValue>() == 40);
    assert!(offset_of!(PacingTuning, allow_hybrid_spin) == 8);
    assert!(offset_of!(PacingTuning, hybrid_spin_time) == 12);
    assert!(offset_of!(PacingTuning, allow_wait_for_single_object_on_fence) == 16);
    assert!(size_of::<RegisterUi>() == 72);
    assert!(offset_of!(RegisterUi, ui) == 16);
    assert!(offset_of!(RegisterUi, flags) == 64);
    assert!(size_of::<PacingTuning>() == 20);
    assert!(offset_of!(Configure, generate_callback) == 40);
    assert!(offset_of!(Configure, generate_user) == 48);
    assert!(offset_of!(Configure, enabled) == 56);
    assert!(offset_of!(Configure, id) == 136);
    assert!(offset_of!(Configure, draw_debug_pacing) == 144);
    assert!(size_of::<Prepare>() == 232);
    assert!(offset_of!(Prepare, render) == 40);
    assert!(offset_of!(Prepare, jitter) == 48);
    assert!(offset_of!(Prepare, scale) == 56);
    assert!(offset_of!(Prepare, depth) == 88);
    assert!(offset_of!(Prepare, motion) == 136);
    assert!(offset_of!(Generate, color) == 24);
    assert!(offset_of!(Generate, output) == 72);
    assert!(offset_of!(Generate, count) == 264);
    assert!(offset_of!(Generate, reset) == 268);
    assert!(offset_of!(Generate, transfer) == 272);
    assert!(offset_of!(Generate, rect) == 284);
    assert!(offset_of!(Generate, luminance) == 276);
    assert!(offset_of!(Generate, frame_id) == 304);
    assert!(offset_of!(Present, source) == 32);
    assert!(offset_of!(Present, ui) == 80);
    assert!(offset_of!(Present, output) == 128);
    assert!(offset_of!(Present, generated) == 176);
    assert!(offset_of!(Present, frame_id) == 184);
};

type CreateFn = unsafe extern "C" fn(*mut *mut c_void, *mut Header, *const c_void) -> u32;
type DestroyFn = unsafe extern "C" fn(*mut *mut c_void, *const c_void) -> u32;
type CallFn = unsafe extern "C" fn(*mut *mut c_void, *mut Header) -> u32;

struct Api {
    create: CreateFn,
    destroy: DestroyFn,
    configure: CallFn,
    query: CallFn,
    dispatch: CallFn,
    /// The SDK's built-in Frame Generation 3 generator and swap chain.
    generator: u64,
    swapchain: u64,
}

static API: OnceLock<Api> = OnceLock::new();

/// A provider for an effect whose version name starts with `version`. A
/// null device enumerates the SDK's built-in providers.
fn find_provider(query: CallFn, effect: u64, device: *mut c_void, version: &[u8]) -> Option<u64> {
    let mut count = 0;
    let mut versions = Versions {
        header: header(GET_VERSIONS),
        effect,
        device,
        count: &mut count,
        ids: null_mut(),
        names: null_mut(),
    };
    // SAFETY: a null context requests version enumeration. The descriptor
    // and its count remain live for both calls.
    if unsafe { query(null_mut(), &mut versions.header) } != OK || !(1..=64).contains(&count) {
        return None;
    }
    let mut ids = vec![0; count as usize];
    let mut names = vec![null(); count as usize];
    versions.ids = ids.as_mut_ptr();
    versions.names = names.as_mut_ptr();
    // SAFETY: both arrays have the capacity in the count slot.
    if unsafe { query(null_mut(), &mut versions.header) } != OK {
        return None;
    }
    ids.into_iter()
        .zip(names)
        .take(count as usize)
        .find_map(|(id, name)| {
            if id == 0 || name.is_null() {
                return None;
            }
            // SAFETY: the API returns static NUL-terminated version names.
            let name = unsafe { CStr::from_ptr(name) }.to_bytes();
            name.starts_with(version).then_some(id)
        })
}

/// Loads AMD's frame generation from `dir` (the FidelityFX SDK's
/// `signedbin`, as for the upscaler); its presence turns frame generation
/// on. The DLL's path, or why it did not load.
pub(crate) fn load(dir: &Path) -> Result<String, String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::System::LibraryLoader::{
        GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32,
        LoadLibraryExW,
    };
    let path = std::path::absolute(dir.join(DLL)).map_err(|e| e.to_string())?;
    if !path.is_file() {
        return Err(format!("no {DLL} there"));
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    // SAFETY: a NUL-terminated path; its own folder and System32 only.
    let module = unsafe {
        LoadLibraryExW(
            wide.as_ptr(),
            null_mut(),
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    };
    if module.is_null() {
        return Err(format!(
            "{DLL} did not load ({})",
            std::io::Error::last_os_error()
        ));
    }
    let find = |name: &CStr| {
        // SAFETY: a loaded module and a NUL-terminated name.
        unsafe { GetProcAddress(module, name.as_ptr().cast()) }
            .map(|f| f as *const c_void)
            .ok_or_else(|| format!("{DLL} has no {}", name.to_string_lossy()))
    };
    // SAFETY: the API's query export, with its signature.
    let query = unsafe { std::mem::transmute::<*const c_void, CallFn>(find(c"ffxQuery")?) };
    let generator = find_provider(query, CREATE, null_mut(), b"3.")
        .ok_or("no built-in Frame Generation 3 provider")?;
    let swapchain = find_provider(query, SWAPCHAIN_CREATE, null_mut(), b"3.")
        .ok_or("no built-in Frame Generation 3 swap chain provider")?;
    // SAFETY: the API's exports, with their signatures.
    let api = unsafe {
        Api {
            create: std::mem::transmute::<*const c_void, CreateFn>(find(c"ffxCreateContext")?),
            destroy: std::mem::transmute::<*const c_void, DestroyFn>(find(c"ffxDestroyContext")?),
            configure: std::mem::transmute::<*const c_void, CallFn>(find(c"ffxConfigure")?),
            query,
            dispatch: std::mem::transmute::<*const c_void, CallFn>(find(c"ffxDispatch")?),
            generator,
            swapchain,
        }
    };
    let _ = API.set(api);
    Ok(path.display().to_string())
}

/// Whether frame generation is on (its DLL loaded).
pub(crate) fn enabled() -> bool {
    API.get().is_some()
}

// Exactly "1", as run.conf writes an empty `VAR=` for off.
fn direct_switch() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let named = |name: &str| std::env::var_os(name).is_some_and(|v| v == "1");
        named("VICTORY_FIDELITYFX_FRAMEGEN_DIRECT") || named("VICTORY_FG_DIRECT")
    })
}

/// Whether frame generation runs without the proxy swap chain
/// (`VICTORY_FIDELITYFX_FRAMEGEN_DIRECT=1` or `VICTORY_FG_DIRECT=1`).
pub(crate) fn direct() -> bool {
    API.get().is_some() && direct_switch()
}

/// `VICTORY_FIDELITYFX_FRAMEGEN_DEBUG`; `NO_SWAPCHAIN_CONTEXT_NOTIFY` is
/// masked out as it would break the proxy.
fn debug_flags() -> u32 {
    static FLAGS: OnceLock<u32> = OnceLock::new();
    *FLAGS.get_or_init(|| {
        std::env::var("VICTORY_FIDELITYFX_FRAMEGEN_DEBUG")
            .ok()
            .and_then(|v| v.trim().parse::<u32>().ok())
            .unwrap_or(0)
            & DEBUG_FLAGS
    })
}

/// Whether frame generation is on (its DLL loaded).

/// With frame generation the present's list is sent ahead like any other
/// (`Host::present_planes`), and the card finishes the frame while the next
/// one is prepared (the default; BigCheese measured 13.7-14.3 real fps
/// against 9.4). `VICTORY_FRAMEGEN_AHEAD=0`: it runs at once and every
/// present waits for all the card's work first.
pub(crate) fn ahead() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("VICTORY_FRAMEGEN_AHEAD").is_ok_and(|v| v.trim() == "0");
        tracing::info!(
            on,
            "FidelityFX frame generation: presents sent ahead (VICTORY_FRAMEGEN_AHEAD)"
        );
        on
    })
}

/// `VICTORY_FG_INPUT_DELAY=1`: use the inputs that were current at the
/// previous present instead of the newest. A title that submits its next
/// frame's velocity pass before this frame's Present hands the generator the
/// next frame's motion; one present of delay pairs it back.
fn input_delay() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_FG_INPUT_DELAY").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("FidelityFX frame generation: inputs delayed by one present (VICTORY_FG_INPUT_DELAY=1)");
        }
        on
    })
}

/// What frame generation needs of an upscaled frame (see
/// `external::FrameInputs`), with the host copies of its depth and motion
/// vectors, which it holds.
#[derive(Clone)]
pub(crate) struct Inputs {
    pub(crate) depth: Arc<HostTexture>,
    pub(crate) motion: Arc<HostTexture>,
    pub(crate) frame: crate::external::FrameInputs,
}

// SAFETY: D3D12 resources are free-threaded; the rest is plain data.
unsafe impl Send for Inputs {}
// SAFETY: as above.
unsafe impl Sync for Inputs {}

static SUBMITTED: Mutex<Option<Inputs>> = Mutex::new(None);
/// Whether an upscale ever gave frame generation its inputs (for the
/// warning when none comes).
static EVER: AtomicBool = AtomicBool::new(false);

/// At an upscale recorded into `list`: its inputs feed the next present
/// once the list is submitted (the present runs after it on the queue).
pub(crate) fn record(list: &HostList, inputs: Inputs) {
    list.defer_host(move || {
        EVER.store(true, Ordering::Relaxed);
        *SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(inputs.clone());
    });
}

fn take_inputs() -> Option<Inputs> {
    SUBMITTED.lock().unwrap_or_else(|e| e.into_inner()).take()
}

struct Context {
    api: &'static Api,
    handle: *mut c_void,
}

// SAFETY: the presenter's mutex serializes every use, including the
// callbacks the proxy makes during Present.
unsafe impl Send for Context {}

impl Context {
    fn create(api: &'static Api, desc: &mut Header) -> Result<Self, u32> {
        let mut ctx = Self {
            api,
            handle: null_mut(),
        };
        // SAFETY: the typed chain and the handle slot live through the call.
        let code = unsafe { (api.create)(&mut ctx.handle, desc, null()) };
        if code == OK && !ctx.handle.is_null() {
            Ok(ctx)
        } else {
            Err(code)
        }
    }

    fn configure(&self, desc: &mut Configure) -> u32 {
        // SAFETY: our context and the matching description.
        unsafe { (self.api.configure)(&mut { self.handle }, &mut desc.header) }
    }

    /// The proxy's UI resource: a texture it composites over every frame it
    /// shows (the UI composition pass writes the output as a render target,
    /// which leaves it with the barrier a transfer-copy path skips).
    fn register_ui(&self, ui: Option<&ID3D12Resource>, size: [u32; 2]) -> u32 {
        let mut desc = RegisterUi {
            header: header(SWAPCHAIN_REGISTER_UI),
            ui: match ui {
                Some(t) => Resource {
                    resource: t.as_raw(),
                    description: [TEXTURE_2D, RGBA8_UNORM, size[0], size[1], 1, 1, 0, 0],
                    state: FFX_PIXEL_COMPUTE_READ,
                },
                None => Resource {
                    resource: null_mut(),
                    description: [0; 8],
                    state: 0,
                },
            },
            flags: UI_PREMULTIPLIED,
        };
        // SAFETY: the proxy's context and the matching description.
        unsafe { (self.api.configure)(&mut { self.handle }, &mut desc.header) }
    }

    /// The proxy's frame pacing: with fence waits ([`PacingTuning`]) or the
    /// SDK's defaults.
    fn pace(&self, fence_waits: bool) -> u32 {
        // (Static: whether the proxy copies the tuning or keeps the pointer,
        // it stays valid.)
        static TUNINGS: std::sync::LazyLock<[PacingTuning; 2]> = std::sync::LazyLock::new(|| {
            [
                PacingTuning::with_fence_waits(false),
                PacingTuning::with_fence_waits(true),
            ]
        });
        let tuning: *const PacingTuning = &TUNINGS[usize::from(fence_waits)];
        let mut desc = KeyValue {
            header: header(SWAPCHAIN_KEY_VALUE),
            key: KEY_FRAME_PACING,
            value: 0,
            ptr: tuning.cast_mut().cast(),
        };
        // SAFETY: the proxy's context and the matching description; the
        // tuning is never written and lives as long as the process.
        unsafe { (self.api.configure)(&mut { self.handle }, &mut desc.header) }
    }

    fn dispatch(&self, desc: &mut Header) -> u32 {
        // SAFETY: our context and the matching description.
        unsafe { (self.api.dispatch)(&mut { self.handle }, desc) }
    }

    fn provider(&self) -> String {
        let mut q = ProviderVersion {
            header: header(PROVIDER_VERSION),
            id: 0,
            name: null(),
        };
        // SAFETY: a provider query on our context.
        let code = unsafe { (self.api.query)(&mut { self.handle }, &mut q.header) };
        if code != OK || q.name.is_null() {
            return String::new();
        }
        // SAFETY: a NUL-terminated name the DLL keeps.
        unsafe { CStr::from_ptr(q.name) }
            .to_string_lossy()
            .into_owned()
    }
}

impl Drop for Context {
    fn drop(&mut self) {
        // SAFETY: owned, and no present is in flight when it is released.
        unsafe { (self.api.destroy)(&mut self.handle, null()) };
    }
}

struct Generator {
    context: Context,
    generated: AtomicU64,
    error: AtomicU32,
}

impl Generator {
    fn fail(&self, code: u32) {
        let _ = self
            .error
            .compare_exchange(OK, code, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// Total interpolated frames generated across presenters (for the HUD).
static TOTAL_GENERATED: AtomicU64 = AtomicU64::new(0);
/// Currently armed frame-generation mode: `0` off/disarmed, `3` FG 3.x.
static ACTIVE_MODE: AtomicU8 = AtomicU8::new(0);

/// Live frame-generation status for the HUD: `(armed_mode, total_generated)`.
pub(crate) fn hud_status() -> (u8, u64) {
    (
        ACTIVE_MODE.load(Ordering::Relaxed),
        TOTAL_GENERATED.load(Ordering::Relaxed),
    )
}

static DIRECT_WARNED: AtomicBool = AtomicBool::new(false);
static DIRECT_CONFIGURED: AtomicBool = AtomicBool::new(false);
static DIRECT_REFUSED: AtomicBool = AtomicBool::new(false);

const REAL: usize = 0;
const GEN: usize = 1;
const PRESENT_US: usize = 2;
const PRESENT_MAX_US: usize = 3;
const PLAIN: usize = 4;
const RESETS: usize = 5;
const TIMED: usize = 6;
const MARK_US: usize = 7;
const MARKS: usize = 5;
static DIRECT_STATS: [AtomicU64; MARK_US + MARKS - 1] =
    [const { AtomicU64::new(0) }; MARK_US + MARKS - 1];

/// A present of the direct path: `generated` or real, `us` inside `Present`.
pub(crate) fn direct_presented(generated: bool, us: u64) {
    DIRECT_STATS[if generated { GEN } else { REAL }].fetch_add(1, Ordering::Relaxed);
    DIRECT_STATS[PRESENT_US].fetch_add(us, Ordering::Relaxed);
    DIRECT_STATS[PRESENT_MAX_US].fetch_max(us, Ordering::Relaxed);
}

/// A real frame the direct path showed without generating one before it.
pub(crate) fn direct_plain() {
    DIRECT_STATS[PLAIN].fetch_add(1, Ordering::Relaxed);
    direct_broken();
}

pub(crate) fn direct_broken() {
    slotting().broken();
}

/// Lists the title's submissions were made of so far.
static UNITS: AtomicU64 = AtomicU64::new(0);
/// The unit count at which the deferred real present is due.
static DUE: AtomicU64 = AtomicU64::new(u64::MAX);
/// The lowest submission number whose landing the slot waits for.
static WATCH: AtomicU64 = AtomicU64::new(u64::MAX);
static DEFERRED: AtomicBool = AtomicBool::new(false);

fn slotting() -> std::sync::MutexGuard<'static, slot::Slot> {
    static SLOT: Mutex<slot::Slot> = Mutex::new(slot::Slot::new());
    SLOT.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn after_submit(units: usize) {
    let n = UNITS.fetch_add(units as u64, Ordering::Relaxed) + units as u64;
    if n >= DUE.load(Ordering::Relaxed)
        && let Some(host) = crate::host::host()
    {
        host.present_deferred(Trigger::Units);
    }
}

/// Whether a real frame is still deferred.
pub(crate) fn idle() -> bool {
    if !DEFERRED.load(Ordering::Relaxed) {
        return false;
    }
    let (started, finished) = crate::host::submissions();
    let due = slotting().idle_due(Instant::now(), finished >= started);
    if due && let Some(host) = crate::host::host() {
        host.present_deferred(Trigger::Idle);
    }
    DEFERRED.load(Ordering::Relaxed)
}

/// Submissions up to `number` landed at `at`; called after `FINISHED` holds it.
pub(crate) fn landed(number: u64, at: crate::clock::Instant) {
    // Pairs with the fence in `watch`: either we see its WATCH or it sees our FINISHED.
    std::sync::atomic::fence(Ordering::SeqCst);
    if number < WATCH.load(Ordering::Relaxed) {
        return;
    }
    let at = std::time::Instant::now()
        .checked_sub(at.elapsed())
        .unwrap_or_else(std::time::Instant::now);
    let mut slot = slotting();
    slot.landed(number, at);
    WATCH.store(slot.watching(), Ordering::Relaxed);
}

fn watch(slot: &mut slot::Slot, now: Instant) {
    WATCH.store(slot.watching(), Ordering::Relaxed);
    std::sync::atomic::fence(Ordering::SeqCst);
    let (_, finished) = crate::host::submissions();
    if finished >= slot.watching() {
        slot.landed(finished, now);
        WATCH.store(slot.watching(), Ordering::Relaxed);
    }
}

/// The present list `fg` was sent, its generated frame presented and its real frame deferred.
pub(crate) fn deferred(fg: u64) {
    let mut slot = slotting();
    let now = Instant::now();
    let due = slot.sent(fg, UNITS.load(Ordering::Relaxed), now);
    watch(&mut slot, now);
    DUE.store(due, Ordering::Relaxed);
    DEFERRED.store(true, Ordering::Relaxed);
}

/// The deferred real frame was presented by `trigger`.
pub(crate) fn deferred_presented(trigger: Trigger) {
    DUE.store(u64::MAX, Ordering::Relaxed);
    DEFERRED.store(false, Ordering::Relaxed);
    let (started, finished) = crate::host::submissions();
    let mut slot = slotting();
    let now = Instant::now();
    slot.presented(trigger, now, started, finished);
    watch(&mut slot, now);
}

/// Drops the upscale's inputs no present will take, so the next ones do not count as replacing them.
pub(crate) fn discard_inputs() {
    drop(take_inputs());
}

/// The `fg_direct` stats line over the last `seconds`.
pub(crate) fn direct_line(seconds: f64) {
    if !direct() || seconds <= 0.0 {
        return;
    }
    let take = |i: usize| DIRECT_STATS[i].swap(0, Ordering::Relaxed);
    let [
        real,
        generated,
        present_us,
        present_max_us,
        plain,
        resets,
        timed,
    ] = [REAL, GEN, PRESENT_US, PRESENT_MAX_US, PLAIN, RESETS, TIMED].map(take);
    let [prepare, inputs, interp, compose] =
        [0, 1, 2, 3].map(|i| take(MARK_US + i) as f64 / 1e3 / timed.max(1) as f64);
    let presents = (real + generated).max(1) as f64;
    let slotted = slotting().take_stats();
    let frames = slotted.frames.max(1) as f64;
    let gaps = slotted.gaps.max(1) as f64;
    tracing::info!(
        target: "stats",
        real = crate::two(real as f64 / seconds),
        gen = crate::two(generated as f64 / seconds),
        without_gen = crate::two(plain as f64 / seconds),
        resets,
        present_ms = crate::two(present_us as f64 / 1e3 / presents),
        present_max_ms = crate::two(present_max_us as f64 / 1e3),
        fg_prepare_ms = crate::two(prepare),
        fg_inputs_ms = crate::two(inputs),
        fg_interp_ms = crate::two(interp),
        fg_compose_ms = crate::two(compose),
        timed,
        slot_units = slotted.units,
        slot_title = slotted.title,
        slot_idle = slotted.idle,
        slot_flush = slotted.flush,
        f = crate::two(slotted.f_sum / frames),
        w = crate::two(slotted.w_sum as f64 / frames),
        gap_ms = crate::two(slotted.gap_ms_sum / gaps),
        half_ms = crate::two(slotted.half_ms_sum / gaps),
        "fg_direct"
    );
}

/// The last app present and its smoothed interval, for the drop rule.
static LAST_PRESENT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
static PRESENT_EMA_MS: Mutex<f32> = Mutex::new(0.0);

/// Whether a generated frame produced now would reach the pacer after the
/// next real frame is due: the drop rule declines it, so the pacer shows the
/// real frame instead of a held, older image after a newer one.
fn too_late_for_slot() -> bool {
    let ema = *PRESENT_EMA_MS.lock().unwrap_or_else(|e| e.into_inner());
    let last = *LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner());
    match last {
        Some(at) if ema > 0.0 => {
            // The slot is inside the interval; past its end the next real is
            // already due, so a generated frame can only be shown out of order.
            at.elapsed().as_secs_f32() * 1000.0 >= ema * late_fraction()
        }
        _ => false,
    }
}

/// `VICTORY_FG_LATE_FRACTION` (default 0.9): fraction of the real interval
/// after which a generated frame is dropped.
fn late_fraction() -> f32 {
    static ON: OnceLock<f32> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_FG_LATE_FRACTION")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .map_or(0.9, |v| v.clamp(0.1, 1.5))
    })
}

/// F7 pauses frame generation and starts it again. The proxy swap chain
/// stays, so a paused present is an ordinary one (as with no upscaled frame).
static PAUSED: AtomicBool = AtomicBool::new(false);

/// The coming present goes through the proxy's interpolation path with the
/// generator told to produce nothing (`generate` writes 0), so the proxy's
/// pacer presents the real frame in its own order. The plain path (generation
/// configured off) posts the present from the app's thread, while the pacer
/// may still be presenting the entry before it — a way for an older real
/// frame to land after a newer one (`VICTORY_FG_PLAIN=1` keeps the old
/// behaviour).
static DECLINE: AtomicBool = AtomicBool::new(false);

/// Whether presents without a generated frame take the proxy's plain path
/// (`VICTORY_FG_PLAIN=1`, the old behaviour, measured with `VICTORY_FG_MARK`).
fn plain_path() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_PLAIN").is_ok_and(|v| v.trim() == "1"))
}

/// Whether F7 has paused frame generation. It starts paused with
/// `VICTORY_FRAMEGEN_PAUSED=1` (F7 turns it on).
pub(crate) fn paused() -> bool {
    static START: std::sync::Once = std::sync::Once::new();
    START.call_once(|| {
        if std::env::var("VICTORY_FRAMEGEN_PAUSED").is_ok_and(|v| v.trim() == "1") {
            PAUSED.store(true, Ordering::Relaxed);
            tracing::info!("FidelityFX frame generation starts paused (VICTORY_FRAMEGEN_PAUSED=1): F7 turns it on");
        }
    });
    PAUSED.load(Ordering::Relaxed)
}

/// The F1 menu's FRAME GENERATION row: the same switch F7 toggles.
pub(crate) fn set_paused(value: bool) {
    // (The start's `VICTORY_FRAMEGEN_PAUSED` is read once, before the first
    // change: a row picked in the menu then wins.)
    let _ = paused();
    PAUSED.store(value, Ordering::Relaxed);
    tracing::info!(
        paused = value,
        "frame generation {}",
        if value { "paused" } else { "on again" }
    );
}

/// Whether a present with frame generation runs at once, after all the
/// card's work ([`ahead`] off and not paused). Paused, a present is an
/// ordinary one, sent ahead: F7 gives the frame rate back, not only the
/// generated frames.
pub(crate) fn present_at_once() -> bool {
    poll_key();
    !ahead() && !paused()
}

/// F7 was pressed since the last call, with one of our windows in front:
/// frame generation paused or started again.
fn poll_key() {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F7};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowThreadProcessId,
    };
    static DOWN: AtomicBool = AtomicBool::new(false);
    // SAFETY: a plain key state query.
    let down = unsafe { GetAsyncKeyState(i32::from(VK_F7)) } < 0;
    if DOWN.swap(down, Ordering::Relaxed) || !down {
        return;
    }
    let mut process = 0;
    // SAFETY: plain queries; room for the answer.
    unsafe { GetWindowThreadProcessId(GetForegroundWindow(), &mut process) };
    if process == std::process::id() {
        let paused = !PAUSED.fetch_xor(true, Ordering::Relaxed);
        tracing::info!(
            paused,
            "F7: FidelityFX frame generation {}",
            if paused { "paused" } else { "on again" }
        );
    }
}

/// `VICTORY_FG_MIN_BASE_FPS` (default 30): below this real-frame rate the
/// interpolation cannot land in its display slot, so none is made.
fn min_base_fps() -> f32 {
    static ON: OnceLock<f32> = OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var("VICTORY_FG_MIN_BASE_FPS")
            .ok()
            .and_then(|v| v.trim().parse::<f32>().ok())
            .unwrap_or(0.0)
    })
}

/// `VICTORY_FG_GUARD=0`: no late-frame guard or drop rule — every present
/// with inputs generates, and the proxy is never switched off between
/// presents (its presenter thread is torn down and re-armed by a configure
/// with generation disabled; measured with `VICTORY_FG_MARK`).
fn guard() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = !std::env::var("VICTORY_FG_GUARD").is_ok_and(|v| v.trim() == "0");
        if !on {
            tracing::info!("FidelityFX frame generation: no late-frame guard (VICTORY_FG_GUARD=0)");
        }
        on
    })
}

/// `VICTORY_FG_ASYNC=1`: let the proxy generate asynchronously instead of
/// holding Present until the generated frame is ready.
fn allow_async() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_FG_ASYNC").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                "FidelityFX frame generation: generating asynchronously (VICTORY_FG_ASYNC=1)"
            );
        }
        on
    })
}

/// `VICTORY_FRAMEGEN_ONLY_GENERATED=1`: the proxy's own frames are the only
/// ones shown, so its pacing owns the display order.
fn only_generated() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_FRAMEGEN_ONLY_GENERATED").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("FidelityFX frame generation: only its frames are shown (VICTORY_FRAMEGEN_ONLY_GENERATED=1)");
        }
        on
    })
}

/// The proxy's call during Present: generate the frames.
unsafe extern "C" fn generate(desc: *mut Generate, user: *mut c_void) -> u32 {
    // SAFETY: the configured callback gets our boxed generator and a live
    // dispatch description the SDK owns.
    let g = unsafe { &*user.cast::<Generator>() };
    if DECLINE.swap(false, Ordering::AcqRel) {
        // SAFETY: a live dispatch description; the proxy presents the real
        // frame of this entry instead.
        unsafe { std::ptr::addr_of_mut!((*desc).count).write(0) };
        trace(desc, true);
        return OK;
    }
    let late = guard() && too_late_for_slot();
    if late {
        if std::env::var("VICTORY_FG_CHECK").is_ok_and(|v| v.trim() == "1") {
            // Automatic detector: the moment a generated frame cannot make
            // its slot (and would be shown after a newer real frame).
            // `panic!` here aborts across the SDK callback with the message.
            panic!(
                "FidelityFX frame generation: generated frame past its slot (interval {:.1} ms); a held/backwards frame follows",
                *PRESENT_EMA_MS.lock().unwrap_or_else(|e| e.into_inner())
            );
        }
        static DROPPED: AtomicU64 = AtomicU64::new(0);
        let n = DROPPED.fetch_add(1, Ordering::Relaxed);
        if n < 40 {
            tracing::info!(
                n,
                "FidelityFX frame generation: generated frame dropped as late"
            );
        }
        // SAFETY: a live dispatch description; no dispatch, and the SDK sees
        // no generated frame, so it presents the real one instead.
        unsafe { std::ptr::addr_of_mut!((*desc).count).write(0) };
        trace(desc, true);
        return OK;
    }
    // SAFETY: as above.
    let code = unsafe { (g.context.api.dispatch)(&mut { g.context.handle }, desc.cast()) };
    if code == OK {
        // SAFETY: the description is live for this call; the SDK may update
        // the generated-frame count in it.
        let count = unsafe { std::ptr::addr_of!((*desc).count).read() };
        g.generated.fetch_add(u64::from(count), Ordering::Relaxed);
        TOTAL_GENERATED.fetch_add(u64::from(count), Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::GeneratedFrames, u64::from(count));
    } else {
        g.error.store(code, Ordering::Relaxed);
    }
    trace(desc, late);
    code
}

/// A FidelityFX resource state as the Direct3D one for a copy.
fn d3d_state(state: u32) -> u32 {
    match state {
        0x80 => 0x0,   // PRESENT
        0x10 => 0x800, // COPY_SOURCE
        0x20 => 0x400, // COPY_DEST
        0x04 => 0x40,  // COMPUTE_READ
        0x08 => 0x80,  // PIXEL_READ
        0x02 => 0x8,   // UNORDERED_ACCESS
        _ => 0x0,
    }
}

/// A barcode read back from what a composite copied: its frame id, whether
/// it was a generated frame, which side of the copy it came from (the
/// source or the output), and the `(present, buffer)` bar it held.
static READS: Mutex<Vec<usize>> = Mutex::new(Vec::new());
static READ_RING: Mutex<Option<Vec<ID3D12Resource>>> = Mutex::new(None);
static READ_ENTRIES: Mutex<Vec<(u64, bool, usize, bool)>> = Mutex::new(Vec::new());
static READ_NEXT: AtomicU32 = AtomicU32::new(0);
/// Two bars are read per present (source and output); leave room for the
/// proxy's queue so a slot is not overwritten before it is mapped.
const READ_SLOTS: usize = 32;
/// The bars of a frame's generated and real callback, to compare them
/// (`VICTORY_FG_ORDER_CHECK=1`): `(frame_id, real present, generated present)`.
static ORDER_PAIRS: Mutex<Vec<(u64, Option<u32>, Option<u32>)>> = Mutex::new(Vec::new());
/// The newest real bar seen, for "a real frame went backwards".
static ORDER_LAST_REAL: AtomicU32 = AtomicU32::new(u32::MAX);

/// `VICTORY_FG_ORDER_CHECK=1`: panic when the bars say the proxy's frames
/// went backwards — a real and a generated frame of one `frame_id` carrying
/// different present numbers, or a real present lower than one already
/// shown. The marker is the metadata; the message names the two numbers.
fn order_check() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_FG_ORDER_CHECK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!("FidelityFX frame generation: marker order is checked, a backwards frame panics (VICTORY_FG_ORDER_CHECK=1)");
        }
        on
    })
}
const BAR_X: u32 = 1816;
const BAR_Y: u32 = 8;

/// Copies the bar of `source` (in copy-source state, in `list`) into a
/// readback slot for `frame_id` (diagnostic, `VICTORY_FG_TRACE_PRESENTS`).
/// `output` says whether this is the copy's destination (what the proxy
/// presents) rather than its source.
unsafe fn note_bar(
    device: *mut c_void,
    list: *mut c_void,
    source: &ID3D12Resource,
    frame_id: u64,
    generated: bool,
    output: bool,
) {
    if device.is_null() || list.is_null() {
        return;
    }
    let mut ring = READ_RING.lock().unwrap_or_else(|e| e.into_inner());
    if ring.is_none() {
        // SAFETY: the proxy's device, live in the callback.
        let device = unsafe { ID3D12Device::from_raw(device) };
        let heap = D3D12_HEAP_PROPERTIES {
            Type: D3D12_HEAP_TYPE_READBACK,
            ..Default::default()
        };
        let pitch = (96 * 4u32).next_multiple_of(256);
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: u64::from(pitch) * 64,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        let mut made = Vec::with_capacity(READ_SLOTS);
        for _ in 0..READ_SLOTS {
            let mut buffer: Option<ID3D12Resource> = None;
            // SAFETY: plain creation of readback buffers.
            let made_one = unsafe {
                device.CreateCommittedResource(
                    &heap,
                    D3D12_HEAP_FLAG_NONE,
                    &desc,
                    D3D12_RESOURCE_STATE_COPY_DEST,
                    None,
                    &mut buffer,
                )
            };
            match (made_one, buffer) {
                (Ok(()), Some(buffer)) => made.push(buffer),
                _ => return,
            }
        }
        std::mem::forget(device);
        *ring = Some(made);
    }
    let ring = ring.as_ref().unwrap();
    let slot = READ_NEXT.fetch_add(1, Ordering::Relaxed) as usize % ring.len();
    let read = &ring[slot];
    // SAFETY: an open command list; a live source and readback buffer.
    let list = unsafe { ID3D12GraphicsCommandList::from_raw(list) };
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a live readback buffer.
        pResource: unsafe { std::mem::transmute_copy(read) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: 96,
                    Height: 64,
                    Depth: 1,
                    RowPitch: (96 * 4u32).next_multiple_of(256),
                },
            },
        },
    };
    let src = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: a live source texture.
        pResource: unsafe { std::mem::transmute_copy(source) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            SubresourceIndex: 0,
        },
    };
    let boxed = D3D12_BOX {
        left: BAR_X,
        top: BAR_Y,
        front: 0,
        right: BAR_X + 96,
        bottom: BAR_Y + 64,
        back: 1,
    };
    // SAFETY: the source is in copy-source state at this point of the
    // callback; the readback slot is ours.
    unsafe {
        list.CopyTextureRegion(&dst, 0, 0, 0, &src, Some(&boxed));
        std::mem::forget(list);
    }
    READ_ENTRIES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .push((frame_id, generated, slot, output));
}

/// Drains the bars read back in the present callbacks (`VICTORY_FG_TRACE_PRESENTS`).
pub(crate) fn drain_bars() {
    if !crate::host::fg_trace_presents() {
        return;
    }
    let mut entries = READ_ENTRIES.lock().unwrap_or_else(|e| e.into_inner());
    if entries.is_empty() {
        return;
    }
    let ring = READ_RING.lock().unwrap_or_else(|e| e.into_inner());
    let Some(ring) = ring.as_ref() else {
        entries.clear();
        return;
    };
    for (frame_id, generated, slot, output) in entries.drain(..) {
        let mut data = std::ptr::null_mut();
        // SAFETY: the copies ran presents ago; the mapping spans the bar.
        let bar = unsafe {
            if ring[slot].Map(0, None, Some(&mut data)).is_err() {
                None
            } else {
                let bytes = std::slice::from_raw_parts(data.cast::<u8>(), 512 * 64);
                let mut pattern = 0u32;
                for i in 0..24usize {
                    let (col, row) = (i % 6, i / 6);
                    let (cx, cy) = (col * 16 + 8, row * 16 + 8);
                    let mut sum = 0u32;
                    for y in (cy - 3)..=(cy + 3) {
                        for x in (cx - 3)..=(cx + 3) {
                            sum += u32::from(bytes[y * 512 + x * 4 + 1]);
                        }
                    }
                    if sum / 49 > 96 {
                        pattern |= 1 << i;
                    }
                }
                let value = pattern.wrapping_mul(0x008b_2f51) & 0x00ff_ffff;
                Some((value >> 2, value & 3))
            }
        };
        // SAFETY: mapped above.
        unsafe { ring[slot].Unmap(0, None) };
        match bar {
            Some((present, buffer)) => {
                tracing::info!(
                    frame_id,
                    generated,
                    output,
                    present,
                    buffer,
                    "FidelityFX frame generation: copied bar"
                );
                // The bar is the frame's metadata: the source's copy says which
                // present it holds (`output=false`; the destination was just
                // verified to match it).
                if !output && order_check() {
                    check_order(frame_id, generated, present);
                }
            }
            None => tracing::info!(
                frame_id,
                generated,
                output,
                "FidelityFX frame generation: copied bar not mapped"
            ),
        }
    }
}

/// [`order_check`]: panics when `present` says the proxy went backwards.
fn check_order(frame_id: u64, generated: bool, present: u32) {
    if !generated {
        let last = ORDER_LAST_REAL.load(Ordering::Relaxed);
        if last != u32::MAX && present < last {
            panic!(
                "FidelityFX frame generation: a real frame went backwards: present {present} after {last} (frame_id {frame_id}); the display would show an older frame"
            );
        }
        ORDER_LAST_REAL.store(present, Ordering::Relaxed);
    }
    let mut pairs = ORDER_PAIRS.lock().unwrap_or_else(|e| e.into_inner());
    let at = pairs.iter().position(|p| p.0 == frame_id);
    let entry = match at {
        Some(i) => &mut pairs[i],
        None => {
            pairs.push((frame_id, None, None));
            pairs.last_mut().unwrap()
        }
    };
    if generated {
        entry.2 = Some(present);
    } else {
        entry.1 = Some(present);
    }
    if let (Some(real), Some(made)) = (entry.1, entry.2)
        && real != made
    {
        panic!(
            "FidelityFX frame generation: frame {frame_id} carries present {made} generated but {real} real; a frame went backwards"
        );
    }
    if pairs.len() > 64 {
        pairs.remove(0);
    }
}

/// The proxy's present callback: the copy the default one does without a
/// registered UI surface, with what it was given logged under
/// `VICTORY_FG_TRACE_PRESENTS` (which resource each composite copies).
unsafe extern "C" fn present(desc: *mut Present, _user: *mut c_void) -> u32 {
    // SAFETY: the proxy passes a live description and command list to the
    // callback it configured.
    let (source, output, list, generated, frame_id) = unsafe {
        let d = &*desc;
        (d.source, d.output, d.list, d.generated, d.frame_id)
    };
    if crate::host::fg_trace_presents() {
        tracing::info!(
            frame_id,
            generated,
            source = source.resource as usize,
            output = output.resource as usize,
            ui = unsafe { (*desc).ui.resource as usize },
            "FidelityFX frame generation: present callback"
        );
    }
    if source.resource.is_null() || output.resource.is_null() {
        return 1;
    }
    if list.is_null() {
        return 1;
    }
    // SAFETY: live interfaces of the proxy's description and callback.
    let (source, output, list) = unsafe {
        (
            ID3D12Resource::from_raw(source.resource),
            ID3D12Resource::from_raw(output.resource),
            ID3D12GraphicsCommandList::from_raw(list),
        )
    };
    let (src_before, dst_before) = (
        D3D12_RESOURCE_STATES(d3d_state(unsafe { (*desc).source.state }) as i32),
        D3D12_RESOURCE_STATES(d3d_state(unsafe { (*desc).output.state }) as i32),
    );
    // SAFETY: the live command list and resources the proxy named; the
    // states are the ones its description gives.
    unsafe {
        list.ResourceBarrier(&[
            crate::host::transition(&source, src_before, D3D12_RESOURCE_STATE_COPY_SOURCE),
            crate::host::transition(&output, dst_before, D3D12_RESOURCE_STATE_COPY_DEST),
        ]);
        if crate::host::fg_trace_presents() {
            let device = unsafe { (*desc).device };
            let raw = std::mem::transmute_copy::<ID3D12GraphicsCommandList, *mut c_void>(&list);
            note_bar(device, raw, &source, frame_id, generated, false);
        }
        list.CopyResource(&output, &source);
        if crate::host::fg_trace_presents() {
            // The bar from the copy's destination too: this is the resource
            // the proxy presents. If the source matches the present number
            // but the output does not, the copy itself is what goes stale.
            let device = unsafe { (*desc).device };
            let raw = std::mem::transmute_copy::<ID3D12GraphicsCommandList, *mut c_void>(&list);
            list.ResourceBarrier(&[crate::host::transition(
                &output,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_COPY_SOURCE,
            )]);
            note_bar(device, raw, &output, frame_id, generated, true);
            list.ResourceBarrier(&[
                crate::host::transition(&output, D3D12_RESOURCE_STATE_COPY_SOURCE, dst_before),
                crate::host::transition(&source, D3D12_RESOURCE_STATE_COPY_SOURCE, src_before),
            ]);
        } else {
            list.ResourceBarrier(&[
                crate::host::transition(&source, D3D12_RESOURCE_STATE_COPY_SOURCE, src_before),
                crate::host::transition(&output, D3D12_RESOURCE_STATE_COPY_DEST, dst_before),
            ]);
        }
    }
    // The references came from `from_raw` without a reference of ours: the
    // proxy owns them, so they are not released here.
    std::mem::forget(source);
    std::mem::forget(output);
    std::mem::forget(list);
    OK
}

/// `VICTORY_FG_TRACE_PRESENTS=1`: what the proxy asked to generate, for which
/// frame id, and what came back.
fn trace(desc: *mut Generate, dropped: bool) {
    if !crate::host::fg_trace_presents() {
        return;
    }
    // SAFETY: the live dispatch description the proxy passed to `generate`.
    let (frame_id, reset, count, output) = unsafe {
        (
            std::ptr::addr_of!((*desc).frame_id).read(),
            std::ptr::addr_of!((*desc).reset).read(),
            std::ptr::addr_of!((*desc).count).read(),
            std::ptr::addr_of!((*desc).output[0]).read().resource,
        )
    };
    tracing::info!(frame_id, reset, count, dropped, output = ?output, "FidelityFX frame generation: generate");
}

pub(crate) const DIRECT_BUFFERS: u32 = 3;
/// The direct path presents both its generated and its real frame with no
/// sync interval: the pacing comes from where the present sits in the queue.
pub(crate) const DIRECT_SYNC_INTERVAL: u32 = 0;

/// Whether the real frame is deferred into the next frame's submissions.
/// At 15 fps and below the deferred image can land after the next generated
/// one, so those present the real frame immediately after the generated one.
pub(crate) fn defer_real() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let ms = std::env::var("VICTORY_FRAME_INTERVAL_MS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite());
        ms.is_none_or(|ms| ms < 60.0)
    })
}

fn direct_failure(code: u32, what: &str) {
    if DIRECT_WARNED.swap(true, Ordering::Relaxed) {
        tracing::debug!(
            code,
            what,
            "FidelityFX frame generation (direct): failed again"
        );
    } else {
        tracing::warn!(
            code,
            what,
            "FidelityFX frame generation (direct): failed; real frames only, a new generator every 2 s"
        );
    }
}

/// The direct path: S (the real frame the generator reads), G (the generated
/// frame) and R (the real frame with the interface, copied to the back buffer
/// when it is presented), and the state of the present sequence.
pub(crate) struct Direct {
    /// Set by a prepare until its dispatch takes it.
    pub(crate) pending: Option<(u64, bool)>,
    /// One set per command-list slot in the air: the frame's scene, generated
    /// and real images and its interface plane are not overwritten while an
    /// earlier present can still read them.
    slots: Vec<SlotTextures>,
    marks: Vec<Option<Marks>>,
    us_per_tick: f64,
    /// The plain swap chain's frame latency handle, waited on before its
    /// back buffer is written again (two presents an app frame would
    /// otherwise queue six deep at `VKD3D_SWAPCHAIN_LATENCY_FRAMES=6`).
    pub(crate) latency_event: Option<HANDLE>,
}

#[derive(Default)]
struct SlotTextures {
    scene: Option<ID3D12Resource>,
    generated: Option<ID3D12Resource>,
    real: Option<ID3D12Resource>,
    ui: Option<ID3D12Resource>,
    cleared: Option<[u32; 4]>,
}

impl Drop for Direct {
    fn drop(&mut self) {
        if let Some(event) = self.latency_event.take() {
            // SAFETY: a handle from GetFrameLatencyWaitableObject, ours to close.
            let _ = unsafe { CloseHandle(event) };
        }
    }
}

pub(crate) struct DirectTextures {
    pub(crate) scene: ID3D12Resource,
    pub(crate) generated: ID3D12Resource,
    pub(crate) real: ID3D12Resource,
}

/// R's state between lists: only copies read it.
pub(crate) const REAL_STATE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_SOURCE;

fn display_texture(
    host: &crate::host::Host,
    display: [u32; 2],
    flags: windows::Win32::Graphics::Direct3D12::D3D12_RESOURCE_FLAGS,
    state: D3D12_RESOURCE_STATES,
    what: &str,
) -> Option<ID3D12Resource> {
    use windows::Win32::Graphics::Direct3D12::*;
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain resource creation on our device.
    let made = unsafe {
        host.device.CreateCommittedResource(
            &D3D12_HEAP_PROPERTIES {
                Type: D3D12_HEAP_TYPE_DEFAULT,
                ..Default::default()
            },
            D3D12_HEAP_FLAG_NONE,
            &D3D12_RESOURCE_DESC {
                Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                Alignment: 0,
                Width: u64::from(display[0]),
                Height: display[1],
                DepthOrArraySize: 1,
                MipLevels: 1,
                Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
                Flags: flags,
            },
            state,
            None,
            &mut texture,
        )
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, what, "FidelityFX frame generation: no texture");
        return None;
    }
    texture
}

struct Marks {
    heap: ID3D12QueryHeap,
    buffer: ID3D12Resource,
    resolved: bool,
}

/// An interface plane as the direct path composes it: our copy of the
/// title's, left in copy-destination state for the panel to draw over until
/// [`UiPlane::finish`].
pub(crate) struct UiPlane {
    texture: ID3D12Resource,
    resource: Resource,
}

impl UiPlane {
    fn new(texture: ID3D12Resource, display: [u32; 2]) -> Self {
        let resource = Resource {
            resource: texture.as_raw(),
            description: [TEXTURE_2D, RGBA8_UNORM, display[0], display[1], 1, 1, 0, 0],
            state: FFX_COMPUTE_READ | FFX_PIXEL_READ,
        };
        Self { texture, resource }
    }

    pub(crate) fn texture(&self) -> &ID3D12Resource {
        &self.texture
    }

    /// Readable by the composer from here on in `list`.
    pub(crate) fn finish(&self, list: &HostList) {
        use windows::Win32::Graphics::Direct3D12::*;
        // SAFETY: an open list; the texture lives through it.
        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(
                &self.texture,
                D3D12_RESOURCE_STATE_COPY_DEST,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
            )])
        }
    }
}

/// Frame generation for one presenter: the proxy swap chain's context and
/// the generator for the current sizes.
pub(crate) struct Presentation {
    api: &'static Api,
    /// `None` on the direct path.
    proxy: Option<Context>,
    /// The direct path's state, when it is the one in use.
    pub(crate) direct: Option<Direct>,
    generator: Option<Box<Generator>>,
    key: Option<([u32; 2], [u32; 2], u32)>,
    armed: bool,
    next_id: u64,
    continuous: u64,
    last_frame: u64,
    base_presents: u32,
    logged: bool,
    /// The inputs of the last prepare, held until its list has run.
    held: Option<Inputs>,
    /// The direct path's interface plane and whether the proxy's was registered.
    ui_texture: Option<ID3D12Resource>,
    ui_registered: bool,
    /// A failed direct generator waits this long before one is made again.
    retry_after: Option<Instant>,
    presents: u64,
    /// Images we have asked the proxy to present (1 a plain frame, 2 with a
    /// generated one), against what it has actually presented — its backlog.
    queued_images: u64,
    /// The proxy's present count at creation.
    base_count: u64,
    /// Presents skipped by the late-frame guard, and why.
    skipped_backlog: u64,
    skipped_gpu_busy: u64,
    /// Inputs of the last present that had them: a present with no fresh
    /// record (the title's velocity pass arrives on its own schedule) reuses
    /// them instead of turning generation off for that frame.
    last_inputs: Option<Inputs>,
    /// A fully transparent UI resource for the proxy (`VICTORY_FG_UI=0`:
    /// none): with one, its composition pass writes every frame it shows as a
    /// render target, which leaves the back buffer with the barrier a plain
    /// copy path does not (the DXGI blit then reads the copy's writes).
    ui: Option<(ID3D12Resource, [u32; 2])>,
    /// `VICTORY_FG_WAIT_LATENCY=1`: the proxy swap chain's frame latency
    /// handle, waited on before a back buffer is written again. Without it the
    /// presents queue 7-10 app frames deep and a present's source is that old
    /// (the present callback's `currentBackBuffer`, `VICTORY_FG_MARK`).
    latency_event: Option<HANDLE>,
    /// Frame generation is on for what the title shows (it has the inputs),
    /// so every present through the proxy goes at the display's sync
    /// interval: a change of interval makes Wine's Direct3D 12 swap chain
    /// (dxgi) recreate its Vulkan swap chain, and an older image could then
    /// be shown again after a newer one (`VICTORY_FG_MARK` captures: a
    /// handful a 20 s window with the interval changing every few presents,
    /// none with one interval throughout).
    paced: bool,
}

impl Drop for Presentation {
    fn drop(&mut self) {
        if let Some(event) = self.latency_event.take() {
            // SAFETY: a handle from GetFrameLatencyWaitableObject, ours to
            // close; the swap chain outlives the presenter's drop.
            let _ = unsafe { CloseHandle(event) };
        }
    }
}

impl Presentation {
    /// The proxy swap chain for `hwnd` and its frame generation, in place
    /// of the plain one; `None` when off, for another format, or if the
    /// proxy is refused (the presenter makes a plain one).
    pub(crate) fn create(
        factory: &IDXGIFactory2,
        queue: &ID3D12CommandQueue,
        hwnd: HWND,
        desc: &DXGI_SWAP_CHAIN_DESC1,
    ) -> Option<(IDXGISwapChain3, Self)> {
        let api = API.get()?;
        if desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM {
            tracing::warn!(
                format = desc.Format.0,
                "FidelityFX frame generation: only an RGBA8 swap chain; presenting without it"
            );
            return None;
        }
        let mut version = Version {
            header: header(SWAPCHAIN_VERSION),
            version: 4 << 22,
        };
        let mut provider = ProviderOverride {
            header: Header {
                kind: OVERRIDE_VERSION,
                next: &mut version.header,
            },
            id: api.swapchain,
        };
        let mut output = null_mut();
        let mut args = SwapchainDesc {
            header: Header {
                kind: SWAPCHAIN_CREATE,
                next: &mut provider.header,
            },
            output: &mut output,
            hwnd,
            desc,
            fullscreen_desc: null(),
            factory: factory.as_raw(),
            queue: queue.as_raw(),
        };
        let proxy = Context::create(api, &mut args.header)
            .inspect_err(|code| {
                tracing::warn!(
                    code,
                    "FidelityFX frame generation: no proxy swap chain; presenting without it"
                )
            })
            .ok()?;
        if output.is_null() {
            return None;
        }
        // SAFETY: the SDK returned an owned IDXGISwapChain4 reference.
        let swap_chain: IDXGISwapChain3 =
            unsafe { IDXGISwapChain4::from_raw(output) }.cast().ok()?;
        tracing::info!(
            provider = proxy.provider(),
            "FidelityFX frame generation: proxy swap chain"
        );
        // SAFETY: a live proxy swap chain.
        let base_count = unsafe { swap_chain.GetLastPresentCount() }
            .map(u64::from)
            .unwrap_or(0);
        if let Some(latency) = frame_latency().or_else(|| wait_latency().then_some(1))
            && let Ok(chain2) = swap_chain.cast::<IDXGISwapChain2>()
        {
            // SAFETY: a live swap chain and a valid latency.
            let result = unsafe { chain2.SetMaximumFrameLatency(latency) };
            tracing::info!(
                latency,
                error = ?result.err(),
                "FidelityFX frame generation: swap chain frame latency set"
            );
        }
        let latency_event = if wait_latency() {
            match swap_chain.cast::<IDXGISwapChain2>() {
                Ok(chain2) => {
                    // SAFETY: a live proxy swap chain.
                    let event = unsafe { chain2.GetFrameLatencyWaitableObject() };
                    if event.is_invalid() {
                        tracing::warn!(
                            "FidelityFX frame generation: no frame latency waitable object; not waiting (VICTORY_FG_WAIT_LATENCY=1)"
                        );
                        None
                    } else {
                        tracing::info!(
                            "FidelityFX frame generation: waiting on the frame latency object before a present (VICTORY_FG_WAIT_LATENCY=1)"
                        );
                        Some(event)
                    }
                }
                Err(e) => {
                    tracing::warn!(error = %e, "FidelityFX frame generation: no IDXGISwapChain2 for the frame latency wait (VICTORY_FG_WAIT_LATENCY=1)");
                    None
                }
            }
        } else {
            None
        };
        if fence_waits() {
            let code = proxy.pace(true);
            tracing::info!(
                code,
                "FidelityFX frame generation: the proxy waits on fence events (VICTORY_FG_FENCE_WAIT=1)"
            );
        }
        Some((
            swap_chain,
            Self {
                api,
                proxy: Some(proxy),
                direct: None,
                generator: None,
                key: None,
                armed: false,
                next_id: 0,
                continuous: 0,
                last_frame: 0,
                base_presents: 0,
                logged: false,
                held: None,
                ui_texture: None,
                ui_registered: false,
                retry_after: None,
                presents: 0,
                queued_images: 0,
                base_count,
                skipped_backlog: 0,
                skipped_gpu_busy: 0,
                last_inputs: None,
                paced: false,
                ui: None,
                latency_event,
            },
        ))
    }

    /// The direct path: a plain swap chain of ours, and the generator without
    /// a proxy. `None` when off or for another format.
    pub(crate) fn direct(queue: &ID3D12CommandQueue, desc: &DXGI_SWAP_CHAIN_DESC1) -> Option<Self> {
        if !direct() {
            if direct_switch() {
                tracing::warn!(
                    "VICTORY_FIDELITYFX_FRAMEGEN_DIRECT=1 needs frame generation (VICTORY_FIDELITYFX_FRAMEGEN=1 with FSR 4)"
                );
            }
            return None;
        }
        let api = API.get()?;
        if desc.Format != DXGI_FORMAT_R8G8B8A8_UNORM {
            tracing::warn!(
                format = desc.Format.0,
                "FidelityFX frame generation (direct): only an RGBA8 swap chain; presenting without it"
            );
            return None;
        }
        // vkd3d-proton's limit counts presents (two per frame here), and a
        // block stalls every submission.
        const LATENCY: &str = "VKD3D_SWAPCHAIN_LATENCY_FRAMES";
        if std::env::var_os(LATENCY).is_none() {
            // SAFETY: Windows locks its environment block; nothing keeps a
            // pointer into it.
            unsafe { std::env::set_var(LATENCY, "6") };
            tracing::info!(
                latency = 6,
                "FidelityFX frame generation (direct): VKD3D_SWAPCHAIN_LATENCY_FRAMES set"
            );
        }
        // SAFETY: a live queue.
        let frequency = unsafe { queue.GetTimestampFrequency() }.unwrap_or(0);
        if debug_flags() & DEBUG_PACING_LINES != 0 {
            tracing::warn!(
                "VICTORY_FIDELITYFX_FRAMEGEN_DEBUG: pacing lines (16) are drawn by the proxy only"
            );
        }
        Some(Self {
            api,
            proxy: None,
            direct: Some(Direct {
                pending: None,
                slots: Vec::new(),
                marks: Vec::new(),
                latency_event: None,
                us_per_tick: if frequency > 0 {
                    1e6 / frequency as f64
                } else {
                    0.0
                },
            }),
            generator: None,
            key: None,
            armed: false,
            next_id: 0,
            continuous: 0,
            last_frame: 0,
            base_presents: 0,
            logged: false,
            held: None,
            ui_texture: None,
            ui_registered: false,
            retry_after: None,
            presents: 0,
            queued_images: 0,
            base_count: 0,
            skipped_backlog: 0,
            skipped_gpu_busy: 0,
            last_inputs: None,
            paced: false,
            ui: None,
            latency_event: None,
        })
    }

    /// Whether presents through the proxy go at the display's sync interval
    /// (frame generation on for what the title shows, and not paused).
    pub(crate) fn paced(&self) -> bool {
        self.paced && !paused()
    }

    /// The proxy swap chain's frame latency handle
    /// (`VICTORY_FG_WAIT_LATENCY=1`), waited on before a present.
    pub(crate) fn latency_event(&self) -> Option<HANDLE> {
        self.latency_event
    }

    /// Sets [`Presentation::paced`], saying when it changes (each change is a
    /// recreate of Wine's Vulkan swap chain).
    fn set_paced(&mut self, paced: bool) {
        if self.paced != paced {
            self.paced = paced;
            tracing::info!(
                paced,
                "FidelityFX frame generation: presents through the proxy at the display's sync interval {}",
                if paced {
                    "from now on"
                } else {
                    "no longer (immediate)"
                }
            );
        }
    }

    /// Frame generation off for the coming presents (another size, or no
    /// upscaled frame): waits for the proxy's queued frames.
    pub(crate) fn disable(&mut self, chain: &IDXGISwapChain3) {
        if !self.armed {
            if let Some(d) = &mut self.direct {
                d.pending = None;
            }
            return;
        }
        if let Some(g) = &self.generator {
            let mut desc = if self.direct.is_some() {
                self.direct_config(false, [0, 0, 0, 0])
            } else {
                self.config(chain, false, [0; 2], None)
            };
            let code = g.context.configure(&mut desc);
            if code != OK {
                tracing::warn!(code, "FidelityFX frame generation: not switched off");
            }
        }
        if let Some(proxy) = &self.proxy {
            let _ = proxy.dispatch(&mut header(SWAPCHAIN_WAIT));
        }
        if let Some(d) = &mut self.direct {
            d.pending = None;
        }
        self.armed = false;
        ACTIVE_MODE.store(0, Ordering::Relaxed);
    }

    /// The configuration for the coming present: generating or not, with
    /// the HUD-less colour `hudless` (in the compute read state when the
    /// Present reads it) or none.
    fn config(
        &self,
        chain: &IDXGISwapChain3,
        armed: bool,
        display: [u32; 2],
        hudless: Option<&HostTexture>,
    ) -> Configure {
        let generator = self.generator.as_deref().filter(|_| armed);
        Configure {
            header: header(CONFIGURE),
            swapchain: chain.as_raw(),
            // (The trace's callback copies as the SDK's default one does
            // without a UI surface, and reads the bar back.)
            present_callback: if crate::host::fg_trace_presents() {
                present as *const c_void
            } else {
                null()
            },
            present_user: null_mut(),
            generate_callback: generator.map(|_| generate as Callback),
            generate_user: generator
                .map_or(null_mut(), |g| std::ptr::from_ref(g).cast_mut().cast()),
            enabled: armed,
            allow_async: armed && allow_async(),
            hudless: hudless.map_or(
                Resource {
                    resource: null_mut(),
                    description: [0; 8],
                    state: 0,
                },
                |h| Resource {
                    resource: h.texture.as_raw(),
                    description: velocity::hudless_description(h),
                    state: FFX_COMPUTE_READ,
                },
            ),
            flags: 0,
            only_generated: armed && only_generated(),
            rect: [0, 0, display[0] as i32, display[1] as i32],
            id: self.next_id,
            // The SDK reads these: they were left outside the struct before
            // (it read past it), so its pacing debug draw saw stack bytes.
            draw_debug_pacing: false,
            pad: [0; 7],
        }
    }

    /// The direct path's configuration: no proxy swap chain, the generator
    /// dispatched into the list we give it, and the frame at `rect`.
    fn direct_config(&self, armed: bool, rect: [u32; 4]) -> Configure {
        Configure {
            header: header(CONFIGURE),
            swapchain: null_mut(),
            present_callback: null(),
            present_user: null_mut(),
            // Direct generates with `DISPATCH` from the host, not the proxy's callback.
            generate_callback: None,
            generate_user: null_mut(),
            enabled: armed,
            allow_async: false,
            hudless: Resource {
                resource: null_mut(),
                description: [0; 8],
                state: 0,
            },
            flags: debug_flags() | NO_SWAPCHAIN_CONTEXT_NOTIFY,
            only_generated: false,
            rect: rect.map(|v| v as i32),
            id: self.next_id,
            draw_debug_pacing: false,
            pad: [0; 7],
        }
    }

    /// Before presenting frame `frame` at `display` size: the generator
    /// configured and given the last submitted upscale's depth and motion
    /// (recorded into `list`, which runs before the present). True if
    /// frames will be generated for this present.
    /// A present the guard passes on: no generated frame, the proxy takes its
    /// plain path, and the configure id still advances by one (the SDK's
    /// `frameID` rule), so a later re-arm never resets it.
    fn skip_present(&mut self, chain: &IDXGISwapChain3) {
        if let Some(g) = &self.generator
            && !plain_path()
        {
            // Generation configured on, but the generator will say no for this
            // present: the pacer still presents the real frame, in order with
            // the entries around it.
            let code = g
                .context
                .configure(&mut self.config(chain, true, [0; 2], None));
            if code != OK {
                tracing::warn!(
                    code,
                    "FidelityFX frame generation: configure failed (declined present)"
                );
            }
            DECLINE.store(true, Ordering::Release);
        } else if let Some(g) = &self.generator {
            let _ = g
                .context
                .configure(&mut self.config(chain, false, [0; 2], None));
        }
        self.armed = false;
        self.next_id += 1;
        self.queued_images += 1;
    }

    pub(crate) fn prepare(
        &mut self,
        chain: &IDXGISwapChain3,
        device: &ID3D12Device,
        list: &HostList,
        display: [u32; 2],
        frame: u64,
        gpu_ready: bool,
    ) -> bool {
        poll_key();
        self.presents += 1;
        // How many images the proxy presented between this app present and the
        // last one: 2 when real+generated, 1 when the generated one was not
        // presented (the case that precedes a held/backwards frame).
        {
            static LAST_COUNT: Mutex<Option<u64>> = Mutex::new(None);
            static HIST: Mutex<[u64; 4]> = Mutex::new([0; 4]);
            let count = unsafe { chain.GetLastPresentCount() }
                .map(u64::from)
                .unwrap_or(0);
            let mut last = LAST_COUNT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = *last {
                let delta = count.saturating_sub(previous).min(3) as usize;
                let mut hist = HIST.lock().unwrap_or_else(|e| e.into_inner());
                hist[delta] += 1;
                if (hist[0] + hist[1] + hist[2] + hist[3]) % 300 == 0 {
                    tracing::info!(
                        frame,
                        one = hist[1],
                        two = hist[2],
                        three_plus = hist[3],
                        zero = hist[0],
                        "FidelityFX frame generation: presents by the proxy per app present (last 300)"
                    );
                }
            }
            *last = Some(count);
        }
        if self.presents == 600 && !EVER.load(Ordering::Relaxed) && !velocity::seen() {
            tracing::warn!(
                "FidelityFX frame generation: 600 presents and neither a FidelityFX upscale nor the velocity pass from the title; nothing to generate from"
            );
        }
        if paused() {
            take_inputs();
            velocity::take();
            velocity::take_hudless();
            self.set_paced(false);
            self.skip_present(chain);
            return false;
        }
        // Headroom gate: the SDK starts the interpolation only after this
        // frame's GPU work, so when a real frame already fills the interval
        // the generated frame cannot make its slot (measured: the pacer then
        // shows a held, older image). Below the threshold, generate nothing.
        {
            let now = std::time::Instant::now();
            let mut last = LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = *last {
                let dt = (now - previous).as_secs_f32() * 1000.0;
                if dt.is_finite() && (1.0..=1000.0).contains(&dt) {
                    let mut ema = PRESENT_EMA_MS.lock().unwrap_or_else(|e| e.into_inner());
                    *ema = if *ema <= 0.0 {
                        dt
                    } else {
                        *ema * 0.85 + dt * 0.15
                    };
                }
            }
            *last = Some(now);
        }
        let slow = {
            let ema = *PRESENT_EMA_MS.lock().unwrap_or_else(|e| e.into_inner());
            ema > 0.0 && 1000.0 / ema < min_base_fps()
        };
        if guard() && slow {
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 20 {
                tracing::info!(
                    frame,
                    min = min_base_fps(),
                    "FidelityFX frame generation: base rate below the headroom gate; no generated frames"
                );
            }
            take_inputs();
            velocity::take();
            velocity::take_hudless();
            self.skip_present(chain);
            return false;
        }
        // The late-frame guard: a generated frame is only made while the
        // pacer has caught up and the previous frame's work has landed.
        // Otherwise it cannot be shown before the next real frame and would
        // either be a wasted dispatch or (as measured) a backwards step.
        let presented = unsafe { chain.GetLastPresentCount() }
            .map(u64::from)
            .unwrap_or(0);
        // In app frames, not queued images: the proxy presents one image for a
        // present whose generated frame it declined, so `queued_images` (two a
        // generated present) overcounts and the backlog never drains. Each app
        // present must have one image presented; more only helps.
        let done = presented.saturating_sub(self.base_count);
        let backlog = self.presents.saturating_sub(done);
        if guard() && (!gpu_ready || backlog >= 2) {
            if !gpu_ready {
                self.skipped_gpu_busy += 1;
            } else {
                self.skipped_backlog += 1;
            }
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 40 {
                tracing::info!(
                    frame,
                    gpu_ready,
                    backlog,
                    skipped_gpu_busy = self.skipped_gpu_busy,
                    skipped_backlog = self.skipped_backlog,
                    "FidelityFX frame generation: late-frame guard skipped generation"
                );
            }
            take_inputs();
            velocity::take();
            velocity::take_hudless();
            self.skip_present(chain);
            return false;
        }
        // An upscale's inputs when the title makes one (Series S), else the
        // velocity pass's (Series X, which lays the world on the frame
        // itself), with the frame before its HUD draw.
        let (mut input, hudless, velocity_pass) = match take_inputs() {
            Some(input) => (Some(input), None, false),
            None => (velocity::take(), velocity::take_hudless(), true),
        };
        // No fresh record since the last present: the newest depth and motion
        // are still the frame's (the title's velocity pass arrives on its own
        // schedule), so reuse them. Turning generation off here made every
        // other present real-only (measured: one≈two in the proxy's
        // presents), which leaves held real frames to shuffle.
        if input.is_some() {
            self.last_inputs = input.clone();
        } else {
            input = self.last_inputs.clone();
        }
        if input_delay() {
            static PREVIOUS: Mutex<Option<Inputs>> = Mutex::new(None);
            let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
            input = std::mem::replace(&mut *previous, input);
        }
        if velocity_pass {
            // The title's present cadence is this frame's time: what the
            // generator interpolates over. The velocity pass's own samples
            // arrive irregularly (a present can carry none), so timing those
            // gave 90-320 ms on a ~53 ms frame and the proxy repeated frames.
            static LAST_PRESENT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            static PRESENT_MS: Mutex<f32> = Mutex::new(0.0);
            let now = std::time::Instant::now();
            let mut last = LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = *last {
                let dt = (now - previous).as_secs_f32() * 1000.0;
                if dt.is_finite() && (1.0..=1000.0).contains(&dt) {
                    let mut ema = PRESENT_MS.lock().unwrap_or_else(|e| e.into_inner());
                    *ema = if *ema <= 0.0 {
                        dt
                    } else {
                        *ema * 0.75 + dt * 0.25
                    };
                }
            }
            *last = Some(now);
            let smoothed = *PRESENT_MS.lock().unwrap_or_else(|e| e.into_inner());
            if smoothed > 0.0
                && let Some(input) = input.as_mut()
            {
                input.frame.frame_time_ms = smoothed;
            }
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 40 {
                tracing::info!(
                    frame,
                    age_ms = velocity::input_age_ms(),
                    delayed = input_delay(),
                    "FidelityFX frame generation: present's inputs"
                );
            }
        }
        // A HUD-less colour is the frame shown, at its size.
        let hudless = hudless.filter(|h| {
            let d = velocity::hudless_description(h);
            [d[2], d[3]] == display
        });
        let Some(input) = input.filter(|i| {
            i.frame
                .render
                .into_iter()
                .zip(display)
                .all(|(r, d)| r > 0 && r <= d)
        }) else {
            // With a generator made, the present still goes through the
            // proxy's pacer (it declines the frame), so the interval and the
            // path stay the same as for the presents around it.
            if self.generator.is_some() {
                self.skip_present(chain);
            } else {
                self.set_paced(false);
                self.disable(chain);
            }
            return false;
        };
        let flags = input.frame.flags & MOTION_DEPTH_FLAGS;
        let key = (display, input.frame.render, flags);
        if self.key != Some(key) {
            self.renew(chain, device, key);
        }
        let Some(g) = &self.generator else {
            return false;
        };
        if ui_resource() && self.ui.as_ref().is_none_or(|(_, size)| *size != display) {
            match transparent_ui(device, display) {
                Some(texture) => {
                    self.ui = Some((texture, display));
                    if let (Some((texture, _)), Some(proxy)) = (&self.ui, &self.proxy) {
                        let code = proxy.register_ui(Some(texture), display);
                        let screen = display;
                        tracing::info!(code, size = ?screen, "FidelityFX frame generation: transparent UI resource registered");
                    }
                }
                None => tracing::warn!("FidelityFX frame generation: no transparent UI resource"),
            }
        }
        let code = g
            .context
            .configure(&mut self.config(chain, true, display, hudless.as_deref()));
        if code != OK {
            tracing::warn!(code, "FidelityFX frame generation: configure failed");
            self.disable(chain);
            return false;
        }
        let reset = input.frame.reset || !self.armed || self.last_frame + 1 != frame;
        if reset && self.next_id > 0 {
            // A gap in the presents (or the title resetting) restarts the
            // interpolation; a run of these is what a juddering picture is.
            static LOGGED: AtomicU32 = AtomicU32::new(0);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 24 {
                tracing::info!(
                    frame,
                    last = self.last_frame,
                    title_reset = input.frame.reset,
                    "FidelityFX frame generation: interpolation reset (a present was skipped)"
                );
            }
        }
        let mut barriers = Vec::new();
        let depth = read(list, &input.depth, input.frame.depth_desc, &mut barriers);
        let motion = read(list, &input.motion, input.frame.motion_desc, &mut barriers);
        if let Some(hudless) = &hudless {
            // The Present reads it, after this list.
            read(
                list,
                hudless,
                velocity::hudless_description(hudless),
                &mut barriers,
            );
            list.keep(&hudless.texture);
        }
        if !barriers.is_empty() {
            // SAFETY: an open list and textures the inputs hold.
            unsafe { list.list.ResourceBarrier(&barriers) };
        }
        list.keep(&input.depth.texture);
        list.keep(&input.motion.texture);
        let mut prepare = Prepare {
            header: header(PREPARE),
            id: self.next_id,
            flags: 0,
            list: list.list.as_raw(),
            render: input.frame.render,
            jitter: input.frame.jitter,
            scale: input.frame.motion_scale,
            time_ms: input.frame.frame_time_ms,
            reset,
            camera: input.frame.camera,
            depth,
            motion,
            // FSR 3's generator reads no camera pose.
            camera_position: [0.0; 3],
            camera_up: [0.0, 1.0, 0.0],
            camera_right: [1.0, 0.0, 0.0],
            camera_forward: [0.0, 0.0, 1.0],
        };
        if crate::host::fg_trace_presents() {
            tracing::info!(
                frame,
                id = self.next_id,
                reset,
                hudless = hudless.is_some(),
                "FidelityFX frame generation: prepared"
            );
        }
        self.armed = true;
        let code = g.context.dispatch(&mut prepare.header);
        if code != OK {
            tracing::warn!(code, "FidelityFX frame generation: prepare failed");
            self.disable(chain);
            return false;
        }
        self.last_frame = frame;
        self.next_id += 1;
        self.queued_images += 2;
        self.continuous += u64::from(!reset);
        self.set_paced(true);
        ACTIVE_MODE.store(3, Ordering::Relaxed);
        if self.next_id == 1 {
            let screen = display;
            let from = if velocity_pass {
                "the velocity pass's"
            } else {
                "the upscale's"
            };
            tracing::info!(
                frame,
                render = ?input.frame.render,
                ?screen,
                hudless = hudless.is_some(),
                "FidelityFX frame generation: first frame's depth and motion given to it, {from}"
            );
        }
        true
    }

    /// The direct path's [`prepare`](Self::prepare): the generator is
    /// configured without a proxy swap chain and `Prepare` goes into `list`.
    pub(crate) fn prepare_direct(
        &mut self,
        chain: &IDXGISwapChain3,
        device: &ID3D12Device,
        list: &HostList,
        display: [u32; 2],
        rect: [u32; 4],
        frame: u64,
    ) -> bool {
        // Light frames (the title's videos, loading screens and menus) are
        // not interpolated: FSR has no scene to generate from there, and a
        // generated frame on one is a jump against the video's own cadence.
        if crate::frame::light_frames() {
            take_inputs();
            velocity::take();
            velocity::take_hudless();
            self.disable(chain);
            return false;
        }
        // An upscale's inputs when the title makes one (Series S), else the
        // velocity pass's (Series X, which lays the world on the frame itself),
        // with the frame before its HUD draw.
        let (mut input, velocity_pass) = match take_inputs().filter(|i| {
            i.frame
                .render
                .into_iter()
                .zip([rect[2], rect[3]])
                .all(|(r, d)| r > 0 && r <= d)
        }) {
            Some(input) => (Some(input), false),
            None => (velocity::take(), true),
        };
        if velocity_pass {
            velocity::take_hudless();
        }
        if input.is_some() {
            self.last_inputs = input.clone();
        } else {
            input = self.last_inputs.clone();
        }
        if input_delay() {
            static PREVIOUS: Mutex<Option<Inputs>> = Mutex::new(None);
            let mut previous = PREVIOUS.lock().unwrap_or_else(|e| e.into_inner());
            input = std::mem::replace(&mut *previous, input);
        }
        if velocity_pass {
            // The title's present cadence is this frame's time (as in the
            // proxy path): the velocity pass's own samples arrive irregularly.
            static LAST_PRESENT: Mutex<Option<std::time::Instant>> = Mutex::new(None);
            static PRESENT_MS: Mutex<f32> = Mutex::new(0.0);
            let now = std::time::Instant::now();
            let mut last = LAST_PRESENT.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(previous) = *last {
                let dt = (now - previous).as_secs_f32() * 1000.0;
                if dt.is_finite() && (1.0..=1000.0).contains(&dt) {
                    let mut ema = PRESENT_MS.lock().unwrap_or_else(|e| e.into_inner());
                    *ema = if *ema <= 0.0 {
                        dt
                    } else {
                        *ema * 0.75 + dt * 0.25
                    };
                }
            }
            *last = Some(now);
            let smoothed = *PRESENT_MS.lock().unwrap_or_else(|e| e.into_inner());
            if smoothed > 0.0
                && let Some(input) = input.as_mut()
            {
                input.frame.frame_time_ms = smoothed;
            }
        }
        let Some(input) = input else {
            static MISSED: AtomicU64 = AtomicU64::new(0);
            let n = MISSED.fetch_add(1, Ordering::Relaxed) + 1;
            if n.is_power_of_two() {
                tracing::warn!(
                    n,
                    frame,
                    armed = self.armed,
                    held = self.held.is_some(),
                    "FidelityFX frame generation (direct): a present found no upscale's inputs"
                );
            }
            self.disable(chain);
            return false;
        };
        static GOT: AtomicU64 = AtomicU64::new(0);
        if GOT.fetch_add(1, Ordering::Relaxed) == 0 {
            tracing::info!(
                frame,
                render = ?input.frame.render,
                frame_time_ms = input.frame.frame_time_ms,
                "FidelityFX frame generation (direct): first upscale inputs"
            );
        }
        self.last_inputs = Some(input.clone());
        if self.retry_after.is_some_and(|after| Instant::now() < after) {
            return false;
        }
        if DIRECT_REFUSED.load(Ordering::Relaxed) {
            return false;
        }
        if self.retry_after.is_some() {
            // The direct path retries with a new generator.
            self.key = None;
        }
        let key = (
            display,
            input.frame.render,
            input.frame.flags & MOTION_DEPTH_FLAGS,
        );
        if self.key != Some(key) {
            self.renew(chain, device, key);
        }
        let Some(g) = &self.generator else {
            return false;
        };
        if g.error.load(Ordering::Acquire) != OK {
            if self.retry_after.is_none() {
                self.failed(chain);
            }
            return false;
        }
        let orphaned = self.direct.as_ref().is_some_and(|d| d.pending.is_some());
        let reset = input.frame.reset || !self.armed || self.last_frame + 1 != frame || orphaned;
        let mut barriers = Vec::new();
        let depth = read(list, &input.depth, input.frame.depth_desc, &mut barriers);
        let motion = read(list, &input.motion, input.frame.motion_desc, &mut barriers);
        if !barriers.is_empty() {
            // SAFETY: an open list and textures the inputs hold.
            unsafe { list.list.ResourceBarrier(&barriers) };
        }
        let code = g.context.configure(&mut self.direct_config(true, rect));
        if !DIRECT_CONFIGURED.load(Ordering::Relaxed) {
            if code == OK {
                DIRECT_CONFIGURED.store(true, Ordering::Relaxed);
                tracing::info!(
                    buffers = DIRECT_BUFFERS,
                    "FidelityFX frame generation (direct): on, without the proxy swap chain; generated in the present's list, the real frame presented within the next frame's submissions"
                );
            } else if code == RUNTIME_ERROR {
                // A DLL without NO_SWAPCHAIN_CONTEXT_NOTIFY fails the
                // swap-chain ABI probe on NULL with this code.
                DIRECT_REFUSED.store(true, Ordering::Relaxed);
                tracing::warn!(
                    code,
                    "FidelityFX frame generation (direct): this DLL refuses to generate without a swap chain (NO_SWAPCHAIN_CONTEXT_NOTIFY); real frames only for this run, the proxy is not used while VICTORY_FIDELITYFX_FRAMEGEN_DIRECT=1"
                );
                return false;
            }
        }
        if code != OK {
            direct_failure(code, "configure");
            g.fail(code);
            self.armed = true;
            self.failed(chain);
            return false;
        }
        let mut prepare = Prepare {
            header: header(PREPARE),
            id: self.next_id,
            flags: debug_flags(),
            list: list.list.as_raw(),
            render: input.frame.render,
            jitter: input.frame.jitter,
            scale: input.frame.motion_scale,
            time_ms: input.frame.frame_time_ms,
            reset,
            camera: input.frame.camera,
            depth,
            motion,
            camera_position: [0.0; 3],
            camera_up: [0.0, 1.0, 0.0],
            camera_right: [1.0, 0.0, 0.0],
            camera_forward: [0.0, 0.0, 1.0],
        };
        let code = g.context.dispatch(&mut prepare.header);
        self.held = Some(input);
        if code != OK {
            direct_failure(code, "prepare");
            g.fail(code);
            self.armed = true;
            self.failed(chain);
            return false;
        }
        self.armed = true;
        self.next_id += 1;
        self.continuous += u64::from(!reset);
        if let Some(d) = &mut self.direct {
            d.pending = Some((self.next_id - 1, reset));
        }
        self.last_frame = frame;
        self.set_paced(false);
        ACTIVE_MODE.store(3, Ordering::Relaxed);
        if self.next_id == 1 {
            let (screen, render, _) = key;
            tracing::info!(
                frame,
                ?render,
                ?screen,
                ?rect,
                "FidelityFX frame generation (direct): first upscaled frame's depth and motion given to it"
            );
        }
        true
    }

    /// The inputs the last prepare recorded, held until its list has run.
    pub(crate) fn take_held(&mut self) -> Option<Inputs> {
        self.held.take()
    }

    /// A new generator for (display, render, flags).
    fn renew(
        &mut self,
        chain: &IDXGISwapChain3,
        device: &ID3D12Device,
        key: ([u32; 2], [u32; 2], u32),
    ) {
        self.disable(chain);
        // The old generator goes only once nothing can use it: the proxy's
        // queued frames call it back (`generate_user` points at it), and the
        // lists sent ahead hold its prepares.
        if let Some(proxy) = &self.proxy {
            let _ = proxy.dispatch(&mut header(SWAPCHAIN_WAIT));
        }
        if self.generator.is_some() {
            crate::host::settle_for_present();
        }
        self.generator = None;
        self.key = Some(key);
        self.continuous = 0;
        self.retry_after = None;
        // SAFETY: the swap chain is live; the presenter serializes us.
        self.base_presents = unsafe { chain.GetLastPresentCount() }.unwrap_or(0);
        self.next_id = 0;
        let (screen, render, flags) = key;
        let mut backend = BackendDx12 {
            header: header(BACKEND_DX12),
            device: device.as_raw(),
        };
        let mut version = Version {
            header: Header {
                kind: VERSION,
                next: &mut backend.header,
            },
            version: (4 << 22) | 2,
        };
        let mut provider = ProviderOverride {
            header: Header {
                kind: OVERRIDE_VERSION,
                next: &mut version.header,
            },
            id: self.api.generator,
        };
        let mut args = Create {
            header: Header {
                kind: CREATE,
                next: &mut provider.header,
            },
            flags,
            display: screen,
            max_render: render,
            format: RGBA8_UNORM,
        };
        match Context::create(self.api, &mut args.header) {
            Ok(context) => {
                let provider = context.provider();
                if provider.starts_with("3.") {
                    tracing::info!(
                        provider,
                        ?screen,
                        ?render,
                        "FidelityFX frame generation: generator for the upscaled frames"
                    );
                    self.generator = Some(Box::new(Generator {
                        context,
                        generated: AtomicU64::new(0),
                        error: AtomicU32::new(0),
                    }));
                } else {
                    tracing::warn!(
                        provider,
                        "FidelityFX frame generation: unexpected generator provider; off"
                    );
                }
            }
            Err(code) => {
                self.failed(chain);
                if self.direct.is_some() {
                    direct_failure(code, "creating the generator");
                } else {
                    tracing::warn!(
                        code,
                        ?screen,
                        ?render,
                        "FidelityFX frame generation: no generator"
                    )
                }
            }
        }
    }

    /// Waits until the proxy's pacer has called Present for every image asked
    /// for so far (`VICTORY_FG_WAIT_PRESENTS=1`): the app does not run ahead of
    /// the images it scheduled, so no back buffer is written while an earlier
    /// image is still to be presented.
    pub(crate) fn wait_presented(&self, _chain: &IDXGISwapChain3) {
        // On by default (off with `VICTORY_FG_WAIT_PRESENTS=0`).
        //
        // `SWAPCHAIN_WAIT` drains the provider's own pacer, not the DXGI
        // present count (which caught nothing). `dispatchInterpolationCommands`
        // takes `replacementSwapBuffers[GetCurrentBackBufferIndex()]` at
        // dispatch time: while the pacer has presents scheduled, that index has
        // advanced past the image the app wrote, and the callback's
        // `currentBackBuffer` is an old image (the bar 7-10 presents back, and
        // the carried-over real frame is the backjump). Waiting on the pacer
        // keeps the index on the frame the app just wrote: measured
        // `VICTORY_FG_MARK`, 0 real-source reversals in 1,304 reals over 91 s,
        // against 48-89 before.
        if std::env::var("VICTORY_FG_WAIT_PRESENTS").is_ok_and(|v| v.trim() == "0") {
            return;
        }
        let Some(proxy) = &self.proxy else {
            return;
        };
        static LOGGED: OnceLock<()> = OnceLock::new();
        LOGGED.get_or_init(|| tracing::info!("FidelityFX frame generation: the pacer is drained before the next present (VICTORY_FG_WAIT_PRESENTS=0 turns it off)"));
        let code = proxy.dispatch(&mut header(SWAPCHAIN_WAIT));
        if code != OK {
            static LOGGED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            if LOGGED.fetch_add(1, Ordering::Relaxed) < 20 {
                tracing::warn!(
                    code,
                    "FidelityFX frame generation: the proxy's present wait failed (VICTORY_FG_WAIT_PRESENTS=1)"
                );
            }
        }
    }

    /// After presenting frame `frame`: a failed generation switches it off;
    /// the first steady stretch is logged with the presents it made.
    pub(crate) fn presented(&mut self, chain: &IDXGISwapChain3, frame: u64) {
        let Some(g) = &self.generator else { return };
        let error = g.error.load(Ordering::Relaxed);
        if error != OK {
            tracing::warn!(error, "FidelityFX frame generation: generating failed; off");
            self.failed(chain);
        } else if !self.logged && self.continuous >= 2 && g.generated.load(Ordering::Relaxed) >= 3 {
            let waited = self
                .proxy
                .as_ref()
                .map_or(OK, |p| p.dispatch(&mut header(SWAPCHAIN_WAIT)));
            // SAFETY: a live swap chain with completed presents.
            let presents = unsafe { chain.GetLastPresentCount() }
                .unwrap_or(0)
                .saturating_sub(self.base_presents);
            tracing::info!(
                frame,
                rendered = self.next_id,
                continuous = self.continuous,
                generated = g.generated.load(Ordering::Relaxed),
                presents,
                waited,
                "FidelityFX frame generation: generated frames"
            );
            self.logged = true;
        }
    }

    pub(crate) fn present_failed(&mut self, chain: &IDXGISwapChain3, code: u32) {
        if let Some(g) = &self.generator {
            g.fail(code);
        }
        self.failed(chain);
    }

    fn failed(&mut self, chain: &IDXGISwapChain3) {
        self.retry_after = Some(Instant::now() + Duration::from_secs(2));
        self.disable(chain);
    }

    pub(crate) fn generated_count(&self) -> u64 {
        self.generator
            .as_ref()
            .map_or(0, |g| g.generated.load(Ordering::Relaxed))
    }
    /// G's bars are cleared here when the frame moved, as the generator writes
    /// only `rect`.
    pub(crate) fn real_texture(&self, slot: usize) -> Option<ID3D12Resource> {
        self.direct.as_ref()?.slots.get(slot)?.real.clone()
    }

    /// Takes the plain swap chain's frame latency handle, so the direct path
    /// can wait for the images it queued before writing a back buffer again.
    pub(crate) fn attach_latency(&mut self, chain: &IDXGISwapChain3) {
        let Some(d) = &mut self.direct else { return };
        if d.latency_event.is_some() {
            return;
        }
        let Ok(chain) = chain.cast::<IDXGISwapChain2>() else { return };
        // SAFETY: a live plain swap chain of ours.
        let result = unsafe { chain.SetMaximumFrameLatency(2) };
        if result.is_err() {
            tracing::warn!(error = ?result, "FidelityFX frame generation (direct): swap chain frame latency not set");
            return;
        }
        // SAFETY: a live plain swap chain of ours.
        let event = unsafe { chain.GetFrameLatencyWaitableObject() };
        if event.is_invalid() {
            tracing::warn!("FidelityFX frame generation (direct): no frame latency waitable object");
            return;
        }
        tracing::info!("FidelityFX frame generation (direct): the swap chain's frame latency is 2, waited on before a back buffer is written again");
        d.latency_event = Some(event);
    }

    pub(crate) fn direct_latency_event(&self) -> Option<HANDLE> {
        self.direct.as_ref()?.latency_event
    }

    pub(crate) fn direct_textures(
        &mut self,
        host: &crate::host::Host,
        list: &HostList,
        slot: usize,
        display: [u32; 2],
        rect: [u32; 4],
    ) -> Option<DirectTextures> {
        use windows::Win32::Graphics::Direct3D12::*;
        let d = self.direct.as_mut()?;
        if d.slots.len() <= slot {
            d.slots.resize_with(slot + 1, SlotTextures::default);
        }
        let stale = |t: &Option<ID3D12Resource>| {
            t.as_ref().is_none_or(|t| {
                // SAFETY: a live resource.
                let have = unsafe { t.GetDesc() };
                [have.Width as u32, have.Height] != display
            })
        };
        let s = &mut d.slots[slot];
        if stale(&s.scene) || stale(&s.generated) || stale(&s.real) {
            let read = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
            let target = D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET;
            s.scene = display_texture(host, display, target, read, "scene");
            s.generated = display_texture(
                host,
                display,
                target | D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
                read,
                "generated",
            );
            s.real = display_texture(host, display, target, REAL_STATE, "real");
            s.cleared = None;
        }
        let textures = DirectTextures {
            scene: s.scene.clone()?,
            generated: s.generated.clone()?,
            real: s.real.clone()?,
        };
        let generated = &textures.generated;
        list.keep(&textures.scene);
        list.keep(generated);
        list.keep(&textures.real);
        if s.cleared != Some(rect) {
            let read = D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE;
            let target = D3D12_RESOURCE_STATE_RENDER_TARGET;
            // SAFETY: an open list; G lives through it.
            unsafe {
                list.list
                    .ResourceBarrier(&[crate::host::transition(generated, read, target)]);
                list.list.ClearRenderTargetView(
                    host.rtv(Some(generated), None),
                    &[0.0, 0.0, 0.0, 1.0],
                    None,
                );
                list.list
                    .ResourceBarrier(&[crate::host::transition(generated, target, read)]);
            }
            s.cleared = Some(rect);
        }
        Some(textures)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn generate_into(
        &mut self,
        chain: &IDXGISwapChain3,
        list: &HostList,
        scene: &ID3D12Resource,
        output: &ID3D12Resource,
        display: [u32; 2],
        rect: [u32; 4],
    ) -> bool {
        let Some((id, reset)) = self.direct.as_mut().and_then(|d| d.pending.take()) else {
            return false;
        };
        let Some(g) = &self.generator else {
            return false;
        };
        let texture = |r: &ID3D12Resource, usage| Resource {
            resource: r.as_raw(),
            description: [
                TEXTURE_2D,
                RGBA8_UNORM,
                display[0],
                display[1],
                1,
                1,
                0,
                usage,
            ],
            state: FFX_COMPUTE_READ | FFX_PIXEL_READ,
        };
        let empty = Resource {
            resource: null_mut(),
            description: [0; 8],
            state: 0,
        };
        let mut desc = Generate {
            header: header(DISPATCH),
            list: list.list.as_raw(),
            color: texture(scene, 0),
            output: [texture(output, FFX_USAGE_UAV), empty, empty, empty],
            count: 1,
            reset,
            transfer: 0,
            luminance: [0.0, 0.0],
            rect: rect.map(|v| v as i32),
            frame_id: id,
        };
        let code = g.context.dispatch(&mut desc.header);
        if code != OK {
            direct_failure(code, "dispatch");
            g.fail(code);
            self.present_failed(chain, code);
            return false;
        }
        g.generated.fetch_add(1, Ordering::Relaxed);
        TOTAL_GENERATED.fetch_add(1, Ordering::Relaxed);
        #[cfg(feature = "diagnostics")]
        crate::copystat::add(crate::copystat::C::GeneratedFrames, 1);
        if reset {
            DIRECT_STATS[RESETS].fetch_add(1, Ordering::Relaxed);
        }
        true
    }

    /// Direct: adds the timestamps of `slot`'s last list, which has run.
    pub(crate) fn marks_landed(&mut self, slot: usize) {
        let Some(d) = &mut self.direct else {
            return;
        };
        let Some(Some(m)) = d.marks.get_mut(slot) else {
            return;
        };
        if !std::mem::take(&mut m.resolved) || d.us_per_tick == 0.0 {
            return;
        }
        let mut t = [0u64; MARKS];
        let size = size_of_val(&t);
        let mut data = null_mut();
        // SAFETY: a read-back buffer of `size` bytes no list writes now.
        unsafe {
            if m.buffer
                .Map(
                    0,
                    Some(&windows::Win32::Graphics::Direct3D12::D3D12_RANGE {
                        Begin: 0,
                        End: size,
                    }),
                    Some(&mut data),
                )
                .is_err()
            {
                return;
            }
            std::ptr::copy_nonoverlapping(data.cast::<u64>(), t.as_mut_ptr(), MARKS);
            m.buffer.Unmap(
                0,
                Some(&windows::Win32::Graphics::Direct3D12::D3D12_RANGE::default()),
            );
        }
        if t.windows(2).any(|w| w[1] < w[0]) {
            return;
        }
        for (i, w) in t.windows(2).enumerate() {
            let us = ((w[1] - w[0]) as f64 * d.us_per_tick) as u64;
            DIRECT_STATS[MARK_US + i].fetch_add(us, Ordering::Relaxed);
        }
        DIRECT_STATS[TIMED].fetch_add(1, Ordering::Relaxed);
        slotting().cost((t[MARKS - 1] - t[0]) as f64 * d.us_per_tick / 1e3);
    }

    pub(crate) fn mark(
        &mut self,
        host: &crate::host::Host,
        list: &HostList,
        slot: usize,
        n: usize,
    ) {
        use windows::Win32::Graphics::Direct3D12::*;
        let Some(d) = &mut self.direct else {
            return;
        };
        if d.marks.len() <= slot {
            d.marks.resize_with(slot + 1, || None);
        }
        if d.marks[slot].is_none() {
            let mut heap: Option<ID3D12QueryHeap> = None;
            // SAFETY: plain object creation.
            let made = unsafe {
                host.device.CreateQueryHeap(
                    &D3D12_QUERY_HEAP_DESC {
                        Type: D3D12_QUERY_HEAP_TYPE_TIMESTAMP,
                        Count: MARKS as u32,
                        NodeMask: 0,
                    },
                    &mut heap,
                )
            };
            let buffer = host.read_back_buffer((MARKS * 8) as u64);
            if let (Ok(()), Some(heap), Some(buffer)) = (made, heap, buffer) {
                d.marks[slot] = Some(Marks {
                    heap,
                    buffer,
                    resolved: false,
                });
            }
        }
        let Some(m) = &mut d.marks[slot] else {
            return;
        };
        // SAFETY: an open list; the heap and buffer live as long as the presenter.
        unsafe {
            list.list
                .EndQuery(&m.heap, D3D12_QUERY_TYPE_TIMESTAMP, n as u32);
            if n + 1 == MARKS {
                list.list.ResolveQueryData(
                    &m.heap,
                    D3D12_QUERY_TYPE_TIMESTAMP,
                    0,
                    MARKS as u32,
                    &m.buffer,
                    0,
                );
                m.resolved = true;
            }
        }
    }

    /// `plane` (in host state `state`), copied in `list` to a texture of
    /// `display` size that the direct path composes over the coming frames.
    /// Scaled into `rect` by `composer` when it does not fill the texture as
    /// it is (a 4K interface over a 1440p frame, black bars); `None` for what
    /// it cannot take, which leaves the interface to the composer of the scene.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn ui_plane(
        &mut self,
        host: &crate::host::Host,
        composer: Option<&mut crate::compose::Composer>,
        slot: usize,
        list: &HostList,
        plane: &ID3D12Resource,
        state: D3D12_RESOURCE_STATES,
        display: [u32; 2],
        rect: [u32; 4],
        scene: DXGI_FORMAT,
    ) -> Option<UiPlane> {
        use windows::Win32::Graphics::Direct3D12::*;
        let rgba8 = |f: DXGI_FORMAT| {
            matches!(
                f,
                DXGI_FORMAT_R8G8B8A8_TYPELESS
                    | DXGI_FORMAT_R8G8B8A8_UNORM
                    | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB
            )
        };
        // SAFETY: a live resource.
        let desc = unsafe { plane.GetDesc() };
        let same_size =
            [desc.Width as u32, desc.Height] == display && rect == [0, 0, display[0], display[1]];
        let scaler = composer
            .filter(|_| !same_size)
            .zip(crate::compose::view(&desc));
        let fits = (same_size || scaler.is_some()) && rgba8(desc.Format) && rgba8(scene);
        if !fits {
            static ONCE: std::sync::Once = std::sync::Once::new();
            let screen = display;
            ONCE.call_once(|| {
                tracing::warn!(plane = ?[desc.Width as u32, desc.Height], plane_format = desc.Format.0,
                    ?screen, scene = scene.0,
                    "FidelityFX frame generation: the interface plane is interpolated with the scene");
            });
            return None;
        }
        let (own, fresh) = self.ui_texture_for(host, slot, display)?;
        if fresh && !same_size {
            let screen = display;
            tracing::info!(plane = ?[desc.Width as u32, desc.Height], ?screen, ?rect,
                "FidelityFX frame generation: the interface plane is scaled to the frame");
        }
        list.keep(&own);
        if let Some((composer, view)) = scaler {
            let read = D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE;
            let mut before = vec![crate::host::transition(
                &own,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )];
            let mut after = vec![crate::host::transition(
                &own,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )];
            if state != read {
                before.push(crate::host::transition(plane, state, read));
                after.push(crate::host::transition(plane, read, state));
            }
            // SAFETY: an open list; both textures live through it.
            unsafe { list.list.ResourceBarrier(&before) };
            let drawn = composer.resample(
                host,
                slot,
                &list.list,
                (plane, view),
                &own,
                (display[0], display[1]),
                (rect[0], rect[1], rect[2], rect[3]),
            );
            // SAFETY: as above; the states return whether or not it was drawn.
            unsafe { list.list.ResourceBarrier(&after) };
            if let Err(e) = drawn {
                // SAFETY: as above; back to the state the next frame expects.
                unsafe {
                    list.list.ResourceBarrier(&[crate::host::transition(
                        &own,
                        D3D12_RESOURCE_STATE_COPY_DEST,
                        D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                    )])
                };
                tracing::warn!(error = %e, "FidelityFX frame generation: the interface plane was not scaled");
                return None;
            }
        } else {
            let mut before = vec![crate::host::transition(
                &own,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )];
            let mut after = Vec::new();
            if state != D3D12_RESOURCE_STATE_COPY_SOURCE {
                before.push(crate::host::transition(
                    plane,
                    state,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                ));
                after.push(crate::host::transition(
                    plane,
                    D3D12_RESOURCE_STATE_COPY_SOURCE,
                    state,
                ));
            }
            // SAFETY: an open list; both textures live through it.
            unsafe {
                list.list.ResourceBarrier(&before);
                list.list.CopyResource(&own, plane);
                if !after.is_empty() {
                    list.list.ResourceBarrier(&after);
                }
            }
        }
        Some(UiPlane::new(own, display))
    }

    /// The panel needs a plane even when the title presents none.
    pub(crate) fn clear_ui(
        &mut self,
        host: &crate::host::Host,
        list: &HostList,
        slot: usize,
        display: [u32; 2],
    ) -> Option<UiPlane> {
        use windows::Win32::Graphics::Direct3D12::*;
        let (own, _) = self.ui_texture_for(host, slot, display)?;
        list.keep(&own);
        // SAFETY: an open list; the texture lives through it.
        unsafe {
            list.list.ResourceBarrier(&[crate::host::transition(
                &own,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
            )]);
            list.list
                .ClearRenderTargetView(host.rtv(Some(&own), None), &[0.0; 4], None);
            list.list.ResourceBarrier(&[crate::host::transition(
                &own,
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                D3D12_RESOURCE_STATE_COPY_DEST,
            )]);
        }
        Some(UiPlane::new(own, display))
    }

    fn ui_texture_for(
        &mut self,
        host: &crate::host::Host,
        slot: usize,
        display: [u32; 2],
    ) -> Option<(ID3D12Resource, bool)> {
        use windows::Win32::Graphics::Direct3D12::*;
        let d = self.direct.as_mut()?;
        if d.slots.len() <= slot {
            d.slots.resize_with(slot + 1, SlotTextures::default);
        }
        let s = &mut d.slots[slot];
        let fresh = s.ui.as_ref().is_none_or(|t| {
            // SAFETY: a live resource.
            let have = unsafe { t.GetDesc() };
            [have.Width as u32, have.Height] != display
        });
        if fresh {
            s.ui = Some(display_texture(
                host,
                display,
                D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                D3D12_RESOURCE_STATE_ALL_SHADER_RESOURCE,
                "interface plane",
            )?);
        }
        Some((s.ui.clone()?, fresh))
    }
}

/// `VICTORY_FG_UI=1`: register a transparent UI resource, so the proxy draws
/// every frame it shows (its UI composition pass) instead of copying it. Its
/// frames then end in a render-target state, whose transition to PRESENT is a
/// barrier the DXGI blit's copy path does not get; the step-backs were the
/// same with it (measured), so it is off unless asked for.
fn ui_resource() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var("VICTORY_FG_UI").is_ok_and(|v| v.trim() == "1"))
}

/// `VICTORY_FG_PRESENT_MS=<ms>`: no present sooner than that after the last
/// one (a steady cadence for the proxy's pacer).
pub(crate) fn pace_presents() {
    static MS: OnceLock<f64> = OnceLock::new();
    let ms = *MS.get_or_init(|| {
        std::env::var("VICTORY_FG_PRESENT_MS")
            .ok()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && (1.0..=1000.0).contains(v))
            .unwrap_or(0.0)
    });
    if ms <= 0.0 {
        return;
    }
    static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(at) = *last {
        let due = at + std::time::Duration::from_secs_f64(ms / 1000.0);
        let now = std::time::Instant::now();
        if due > now {
            std::thread::sleep(due - now);
        }
    }
    *last = Some(std::time::Instant::now());
}

/// A transparent RGBA8 texture of `size` for the proxy's UI composition.
fn transparent_ui(device: &ID3D12Device, size: [u32; 2]) -> Option<ID3D12Resource> {
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Width: u64::from(size[0]),
        Height: size[1],
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        ..Default::default()
    };
    let heap = D3D12_HEAP_PROPERTIES {
        Type: D3D12_HEAP_TYPE_DEFAULT,
        ..Default::default()
    };
    let mut texture: Option<ID3D12Resource> = None;
    // SAFETY: plain creation of a card texture, in the state the proxy reads
    // it in (committed memory comes zeroed: transparent).
    let made = unsafe {
        device.CreateCommittedResource(
            &heap,
            crate::host::not_resident(),
            &desc,
            D3D12_RESOURCE_STATES(
                (D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE.0
                    | D3D12_RESOURCE_STATE_PIXEL_SHADER_RESOURCE.0) as i32,
            ),
            None,
            &mut texture,
        )
    };
    if let Err(e) = made {
        tracing::warn!(error = %e, ?size, "FidelityFX frame generation: no transparent UI texture");
        return None;
    }
    let texture = texture?;
    let _ = crate::host::resident(&texture);
    Some(texture)
}

/// `copy` as frame generation reads it (compute read), moved there in
/// `list` (`barriers` gets the transition, if any).
fn read(
    list: &HostList,
    copy: &Arc<HostTexture>,
    description: [u32; 8],
    barriers: &mut Vec<D3D12_RESOURCE_BARRIER>,
) -> Resource {
    barriers.extend(list.move_texture(copy, HOST_NON_PIXEL_SHADER_RESOURCE));
    Resource {
        resource: copy.texture.as_raw(),
        description,
        state: FFX_COMPUTE_READ,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_the_dll_frame_generation_stays_off() {
        let dir = std::env::temp_dir().join("victory-no-framegen");
        let _ = std::fs::create_dir_all(&dir);
        assert!(load(&dir).unwrap_err().contains(DLL));
    }

    #[test]
    fn selects_the_builtin_three_provider_for_each_effect() {
        unsafe extern "C" fn query(ctx: *mut *mut c_void, desc: *mut Header) -> u32 {
            // SAFETY: find_provider passes its live Versions descriptor.
            let versions = unsafe { &mut *desc.cast::<Versions>() };
            if !ctx.is_null() || versions.header.kind != GET_VERSIONS || !versions.device.is_null()
            {
                return 1;
            }
            let provider_id = match versions.effect {
                CREATE => 31,
                SWAPCHAIN_CREATE => 32,
                _ => return 1,
            };
            // SAFETY: count is live. On the second call both arrays have two entries.
            unsafe {
                if versions.ids.is_null() && versions.names.is_null() {
                    *versions.count = 2;
                } else if *versions.count == 2
                    && !versions.ids.is_null()
                    && !versions.names.is_null()
                {
                    *versions.ids = 40;
                    *versions.ids.add(1) = provider_id;
                    *versions.names = c"4.0.2".as_ptr();
                    *versions.names.add(1) = c"3.1.6".as_ptr();
                } else {
                    return 1;
                }
            }
            OK
        }

        assert_eq!(find_provider(query, CREATE, null_mut(), b"3."), Some(31));
        assert_eq!(
            find_provider(query, SWAPCHAIN_CREATE, null_mut(), b"3."),
            Some(32)
        );
    }
}
