//! Opt-in, single-viewer 4K page changes on a running software AV1 stream.
//! Only the independent page is special. Ordinary AV1 deltas follow it.
use base::message_proto::{EncodedVideoFrame, EncodedVideoFrames, VideoFrame};
use scrap::{
    codec::{Decoder, Encoder},
    EncodeInput, ImageFormat, ImageRgb, TraitPixelBuffer,
};
use sha2::{Digest, Sha256};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, OnceLock,
};

const W: usize = 3840;
const H: usize = 2160;
const N: usize = W * H;
const PLANAR: usize = N * 3 / 2;
const CAP: usize = 128 * 1024;
const HEADER: usize = 12;
const MAX_DICT: usize = 3 * 1024 * 1024;
const MAGIC: [u8; 4] = *b"GDP1";

pub(crate) fn enabled() -> bool {
    static OPT_IN: OnceLock<bool> = OnceLock::new();
    *OPT_IN.get_or_init(|| {
        cfg!(all(
            any(target_os = "linux", windows),
            feature = "flutter",
            target_endian = "little",
            target_pointer_width = "64"
        )) && std::env::var("GEODOMDESK_AV1_FIRST_PAGE").as_deref() == Ok("1")
    })
}

// This permit belongs to a single connection, including all its displays.
// A stream reset or a newly assigned connection number must not revive it.
#[derive(Clone, Default)]
pub(crate) struct Permit(Arc<AtomicBool>);

impl Permit {
    pub(crate) fn retire(&self) {
        self.0.store(true, Ordering::Release);
    }
    pub(crate) fn available(&self) -> bool {
        !self.0.load(Ordering::Acquire)
    }
    pub(crate) fn take(&self, owner: Option<&Self>) -> bool {
        owner.is_some_and(|other| Arc::ptr_eq(&self.0, &other.0))
            && !self.0.swap(true, Ordering::AcqRel)
    }
}
pub(crate) fn eligible(viewers: usize, joining: bool, recording: bool, ready: bool) -> bool {
    viewers == 1 && !joining && !recording && ready
}

fn band_height(raw: &[u32]) -> (usize, usize) {
    // Estimate the vertical interval of repeated horizontal contrast.
    let mut activity = [0u16; H];
    for (n, row) in raw.chunks_exact(W).enumerate() {
        activity[n] = (1..W)
            .step_by(7)
            .map(|x| u16::from(row[x] != row[x - 1]))
            .sum();
    }
    let sum = activity[48..].iter().map(|&x| x as usize).sum::<usize>();
    if sum < 5 * H {
        return (8, 0);
    }
    let mut best = (sum / 2, 8);
    for pitch in 10..=48 {
        let error = (48..H)
            .map(|i| activity[i].abs_diff(activity[i - pitch]) as usize)
            .sum::<usize>();
        if error + sum / 100 < best.0 {
            best = (error, pitch)
        }
    }
    let k = best.1;
    let mut weights = [0usize; 48];
    for (n, &v) in activity.iter().enumerate() {
        weights[n % k] += v as usize
    }
    // Put the boundary in a quiet gap so a glyph stays in one band.
    let first = (0..k)
        .min_by_key(|&i| (0..6).map(|j| weights[(i + k + j - 3) % k]).sum::<usize>())
        .unwrap();
    (k, first)
}

// Repeat short vertical runs by dictionary index. No cross-frame history.
// The transmitted header gives the column height, top inset and dictionary
// length. The dimensions and number of indices are derived, never supplied.
fn bands(k: usize, top: usize) -> impl Iterator<Item = (usize, usize)> {
    (top > 0)
        .then_some((0, top))
        .into_iter()
        .chain((top..H).step_by(k).map(move |y| (y, k.min(H - y))))
}

fn encode(frame: &[u32]) -> Option<Vec<u8>> {
    if frame.len() != N {
        return None;
    }
    let (k, top) = band_height(frame);
    let count = ((H - top).div_ceil(k) + usize::from(top > 0)) * W;
    let mut index = vec![0u16; 1 << 17];
    let mut dict = Vec::<u32>::new();
    let mut raw = Vec::with_capacity(count * 2);
    let mut col = [0u32; 48];
    for (y, lines) in bands(k, top) {
        for x in 0..W {
            let mut hash = 2137213387u32;
            for r in 0..lines {
                col[r] = frame[(y + r) * W + x] | 0xff000000;
                hash = hash
                    .rotate_left(5)
                    .wrapping_add(col[r])
                    .wrapping_mul(0x9e3779b1);
            }
            col[lines..k].fill(0);
            let mut slot = (hash >> 15) as usize;
            let mut found = None;
            for _ in 0..64 {
                let id = index[slot] as usize;
                if id == 0 {
                    let id = dict.len() / k + 1;
                    if id > 65535 || (dict.len() + k) * 4 > MAX_DICT {
                        return None;
                    }
                    index[slot] = id as u16;
                    dict.extend_from_slice(&col[..k]);
                    found = Some(id);
                    break;
                }
                if dict[(id - 1) * k..id * k] == col[..k] {
                    found = Some(id);
                    break;
                }
                slot = (slot + 1) & (index.len() - 1);
            }
            raw.extend_from_slice(&(found? as u16).to_le_bytes());
        }
    }
    for v in &dict {
        raw.extend_from_slice(&v.to_le_bytes());
    }
    let mut packet = vec![0u8; 32 + CAP];
    let bytes = &mut packet[32..];
    bytes[..4].copy_from_slice(&MAGIC);
    bytes[4..8].copy_from_slice(&((k | top << 8) as u32).to_le_bytes());
    bytes[8..12].copy_from_slice(&((dict.len() / k) as u32).to_le_bytes());
    let used = zstd::bulk::Compressor::new(6)
        .ok()?
        .compress_to_buffer(&raw, &mut bytes[HEADER..])
        .ok()?;
    packet.truncate(32 + HEADER + used);
    Some(packet)
}

fn decode(packet: &[u8]) -> Option<Vec<u32>> {
    if !(HEADER + 1..=CAP).contains(&packet.len()) || packet[..4] != MAGIC {
        return None;
    }
    let layout = u32::from_le_bytes(packet[4..8].try_into().ok()?) as usize;
    let entries = u32::from_le_bytes(packet[8..12].try_into().ok()?) as usize;
    let (k, top) = (layout & 255, layout >> 8);
    if !(8..=48).contains(&k)
        || top >= k
        || !(1..=65535).contains(&entries)
        || entries * k * 4 > MAX_DICT
    {
        return None;
    }
    let count = ((H - top).div_ceil(k) + usize::from(top > 0)) * W;
    let n = count * 2 + entries * k * 4;
    let raw = &packet[HEADER..];
    if zstd::zstd_safe::find_frame_compressed_size(raw).ok()? != raw.len()
        || zstd::zstd_safe::get_frame_content_size(raw).ok()?? != n as u64
    {
        return None;
    }
    let mut z = zstd::bulk::Decompressor::new().ok()?;
    z.window_log_max(23).ok()?;
    let data = z.decompress(raw, n).ok()?;
    if data.len() != n {
        return None;
    }
    let mut map = data[..count * 2].chunks_exact(2);
    let dict: Vec<_> = data[count * 2..]
        .chunks_exact(4)
        .map(|s| u32::from_le_bytes(s.try_into().unwrap()))
        .collect();
    let mut out = vec![0u32; N];
    for (y, lines) in bands(k, top) {
        for x in 0..W {
            let id = u16::from_le_bytes(map.next()?.try_into().ok()?) as usize;
            if id == 0 || id > entries {
                return None;
            }
            for r in 0..lines {
                out[(y + r) * W + x] = dict[(id - 1) * k + r];
            }
        }
    }
    Some(out)
}

fn text_page(raw: &[u32]) -> bool {
    // Don't spend a full encode on blank screens, cursors or small overlays.
    let mut busy = 0usize;
    for y in (19..H).step_by(43) {
        for x in (11..W - 64).step_by(163) {
            let start = y * W + x;
            let row = &raw[start..start + 64];
            if row
                .windows(2)
                .filter(|w| (w[0] ^ w[1]) & 0xffffff != 0)
                .take(6)
                .count()
                == 6
            {
                busy += 1;
                if busy >= 60 {
                    return true;
                }
            }
        }
    }
    false
}

#[derive(Default)]
pub(crate) struct PageSender {
    attempted: bool,
}
impl PageSender {
    pub(crate) fn retire(&mut self) {
        self.attempted = true;
    }

    #[cfg(not(any(target_os = "linux", windows)))]
    pub(crate) fn prepare(&mut self, _pixels: &impl TraitPixelBuffer) -> Option<Vec<u8>> {
        None
    }

    #[cfg(any(target_os = "linux", windows))]
    pub(crate) fn prepare(&mut self, pixels: &impl TraitPixelBuffer) -> Option<Vec<u8>> {
        if self.attempted
            || pixels.pixfmt() != scrap::Pixfmt::BGRA
            || (pixels.width(), pixels.height()) != (W, H)
            || pixels.stride() != [4 * W]
            || pixels.data().len() != N * 4
        {
            return None;
        }
        let src = bytemuck::try_cast_slice::<u8, u32>(pixels.data()).ok()?;
        if !text_page(src) {
            return None;
        }
        // Bound both work and memory even if the page does not compress well.
        self.retire();
        encode(src)
    }
}

// A rejected page after the encoder has been changed must restart the stream.
// Returning "not applicable" is only safe before installing a reference.
pub(crate) fn package(
    mut data: Vec<u8>,
    display: usize,
    pts: i64,
    encoder: &mut Encoder,
    input: &EncodeInput,
) -> Result<Option<VideoFrame>, ()> {
    let Some(plane) = input.yuv().ok().and_then(|buf| buf.get(..PLANAR)) else {
        return Ok(None);
    };
    data.get_mut(..32)
        .ok_or(())?
        .copy_from_slice(&Sha256::digest(plane));
    let Some(key) = encoder.page_key(input, pts).map_err(|_| ())? else {
        return Ok(None);
    };
    let first = key
        .av1s()
        .frames
        .first()
        .filter(|f| f.key && !f.data.is_empty() && f.data.len() <= 8192 && f.pts == pts)
        .ok_or(())?;
    let mut vf = VideoFrame::new();
    vf.display = display as i32;
    vf.set_av1_page(EncodedVideoFrames {
        frames: vec![
            EncodedVideoFrame {
                data: data.into(),
                key: true,
                pts,
                ..Default::default()
            },
            first.clone(),
        ],
        ..Default::default()
    });
    Ok(Some(vf))
}

pub(crate) fn render(
    frames: &EncodedVideoFrames,
    rgb: &mut ImageRgb,
    decoder: &mut Decoder,
) -> Option<()> {
    let [item, key] = frames.frames.as_slice() else {
        return None;
    };
    if !enabled()
        || !(32 + HEADER + 1..=32 + CAP).contains(&item.data.len())
        || !item.key
        || !key.key
        || item.pts != key.pts
        || !(1..=8192).contains(&key.data.len())
        || !matches!(rgb.fmt(), ImageFormat::ABGR)
        || !matches!(rgb.align(), 1 | 64)
    {
        return None;
    }
    let (expected, body) = item.data.split_at(32);
    let page = decode(body)?;
    if page.iter().any(|&v| v >> 24 != 255) {
        return None;
    }
    let mut plane = vec![0u8; PLANAR];
    // SAFETY: decode returned exactly W*H BGRA pixels. All three non-overlapping
    // destination planes have their complete stride times height allocated.
    let rc = unsafe {
        scrap::convert::ARGBToI420(
            page.as_ptr() as *const u8,
            (W * 4) as i32,
            plane.as_mut_ptr(),
            W as i32,
            plane.as_mut_ptr().add(N),
            (W / 2) as i32,
            plane.as_mut_ptr().add(N + N / 4),
            (W / 2) as i32,
            W as i32,
            H as i32,
        )
    };
    if rc != 0 || expected != &Sha256::digest(&plane)[..] {
        return None;
    }
    decoder.load_page(&key.data, &plane).ok()?;
    rgb.raw.resize(N * 4, 0);
    for (&v, p) in page.iter().zip(rgb.raw.chunks_exact_mut(4)) {
        let [b, g, r, a] = v.to_le_bytes();
        p.copy_from_slice(&[r, g, b, a]);
    }
    rgb.w = W;
    rgb.h = H;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_requires_a_single_ready_viewer_without_recording() {
        for count in 0..=3 {
            for flags in 0..8 {
                assert_eq!(
                    eligible(count, flags & 1 != 0, flags & 2 != 0, flags & 4 != 0),
                    count == 1 && flags == 4
                );
            }
        }
        let first = Permit::default();
        let next = Permit::default();
        assert!(!first.take(None));
        assert!(!first.take(Some(&next)));
        assert!(first.take(Some(&first.clone())));
        assert!(!first.take(Some(&first)));
        assert!(next.available());
        next.retire();
        assert!(!next.take(Some(&next)));
    }

    #[test]
    fn page_pixels_round_trip_and_truncation_is_rejected() {
        let mut src = vec![0xfffefefe; N];
        assert!(!text_page(&src));
        for y in 0..H {
            for x in (0..W).step_by(10) {
                src[y * W + x] = 0xff010200 + (y % 13) as u32;
            }
        }
        assert!(text_page(&src));
        let packet = encode(&src).unwrap();
        let body = &packet[32..];
        assert_eq!(decode(body).unwrap(), src);
        assert!(decode(&body[..body.len() - 1]).is_none());
        let mut invalid = body.to_vec();
        invalid[4] = 0;
        assert!(decode(&invalid).is_none());
        assert!(decode(&[0u8; HEADER]).is_none());
        assert!(encode(&src[..N - 1]).is_none());
    }
}
