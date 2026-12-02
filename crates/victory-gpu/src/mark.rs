//! `VICTORY_FG_MARK=1`: each presented back buffer gets the present number
//! drawn onto it as a black-and-white barcode (6x4 patches of 16 px, top
//! right), so a captured stream says which present's content a shown frame
//! holds.
//!
//! It answers the frame generation question the pixels alone cannot: a frame
//! that steps back in time carries either
//! - an older number (an older *back buffer* was shown), or
//! - this present's number while the scene is old: the generator's
//!   interpolated output (the panel and the marker come from the real frame
//!   through the HUD-less colour) repeated an earlier image.
//!
//! The marker is UI here: it is drawn after the HUD-less copy of the scene,
//! so the proxy takes it from the real frame on its interpolated ones too.
//! Diagnostics only; off by default, and the copy is 24 KiB a present.

use std::sync::Mutex;
use std::sync::OnceLock;

use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_R8G8B8A8_UNORM;

use crate::host::{Host, HostList};

/// A patch's side in pixels, and the grid it makes.
const PATCH: u32 = 16;
const COLUMNS: u32 = 6;
const ROWS: u32 = 4;
const WIDTH: u32 = PATCH * COLUMNS;
const HEIGHT: u32 = PATCH * ROWS;
/// Gap to the output's top and right edges.
const MARGIN: u32 = 8;
/// Upload buffers kept turning: a present's copy may still be in the air when
/// the CPU writes the next number.
const RING: usize = 16;

pub(crate) fn wanted() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| {
        let on = std::env::var("VICTORY_FG_MARK").is_ok_and(|v| v.trim() == "1");
        if on {
            tracing::info!(
                width = WIDTH,
                height = HEIGHT,
                "frame marker: the present number is drawn top right (VICTORY_FG_MARK=1)"
            );
        }
        on
    })
}

struct Marker {
    uploads: Vec<(ID3D12Resource, *mut u8)>,
    pitch: u32,
    turn: usize,
    size: u64,
}

// SAFETY: D3D12 resources are free-threaded; the presenter serializes use.
unsafe impl Send for Marker {}

static MARKER: Mutex<Option<Marker>> = Mutex::new(None);

impl Marker {
    fn make(host: &Host) -> Option<Self> {
        let pitch = (WIDTH * 4).next_multiple_of(256);
        let size = u64::from(pitch) * u64::from(HEIGHT);
        let uploads = (0..RING).map(|_| host.upload_buffer(size)).collect::<Option<Vec<_>>>()?;
        Some(Self { uploads, pitch, turn: 0, size })
    }

    /// Writes `number` into the next upload buffer as its patches and hands
    /// back the buffer to copy from.
    ///
    /// The number is scrambled with an odd multiplier (`0x3779b1`, inverted by
    /// `0x8b2f51` mod 2^24), so that consecutive presents differ in half
    /// their bits: a patch pattern that is not a present's number is a mix,
    /// and a full pattern that decodes to an older present is that present's
    /// image, not a blend of two.
    fn fill(&mut self, number: u64) -> (ID3D12Resource, *mut u8) {
        let (texture, bytes) = &self.uploads[self.turn];
        self.turn = (self.turn + 1) % self.uploads.len();
        let patterned = (number as u32).wrapping_mul(0x0037_79b1) & 0x00ff_ffff;
        // SAFETY: a mapped upload buffer of `size` bytes this ring owns.
        let pixels = unsafe { std::slice::from_raw_parts_mut(*bytes, self.size as usize) };
        pixels.fill(0);
        for bit in 0..(COLUMNS * ROWS) {
            if patterned >> bit & 1 == 0 {
                continue;
            }
            let (column, row) = (bit % COLUMNS, bit / COLUMNS);
            for y in 0..PATCH {
                let at = ((row * PATCH + y) * self.pitch + column * PATCH * 4) as usize;
                pixels[at..at + (PATCH * 4) as usize].fill(255);
            }
        }
        (texture.clone(), *bytes)
    }
}

/// Draws present `frame`'s number onto `back` (in the copy-destination state,
/// as the panel and the menu leave it), in the list that is about to be sent.
pub(crate) fn draw(host: &Host, list: &HostList, back: &ID3D12Resource, (width, height): (u32, u32), frame: u64) {
    if !wanted() || width < WIDTH + MARGIN * 2 || height < HEIGHT + MARGIN * 2 {
        return;
    }
    let mut held = MARKER.lock().unwrap_or_else(|e| e.into_inner());
    let marker = match held.as_mut() {
        Some(marker) => marker,
        None => {
            let Some(marker) = Marker::make(host) else {
                tracing::warn!("frame marker: no upload buffer; no numbers drawn");
                return;
            };
            held.insert(marker)
        }
    };
    let (source, _) = marker.fill(frame & 0x00ff_ffff);
    let src = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: the same 8 bytes a live ID3D12Resource is; the location is
        // only read by the copy below.
        pResource: unsafe { std::mem::transmute_copy(&source) },
        Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
            PlacedFootprint: D3D12_PLACED_SUBRESOURCE_FOOTPRINT {
                Offset: 0,
                Footprint: D3D12_SUBRESOURCE_FOOTPRINT {
                    Format: DXGI_FORMAT_R8G8B8A8_UNORM,
                    Width: WIDTH,
                    Height: HEIGHT,
                    Depth: 1,
                    RowPitch: marker.pitch,
                },
            },
        },
    };
    let dst = D3D12_TEXTURE_COPY_LOCATION {
        // SAFETY: as above, for the live back buffer.
        pResource: unsafe { std::mem::transmute_copy(back) },
        Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
        Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 { SubresourceIndex: 0 },
    };
    // SAFETY: an open list; the back buffer is the copy destination, the
    // upload buffer is live for the process.
    unsafe {
        list.list.CopyTextureRegion(&dst, width - WIDTH - MARGIN, MARGIN, 0, &src, None);
    }
}
