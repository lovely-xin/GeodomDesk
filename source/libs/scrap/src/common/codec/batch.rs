//! Codec images are borrowed until the next decode, which includes a flush.
use crate::{GoogleImage, ImageRgb};
use base::message_proto::Chroma;
use hbb_common::{bail, ResultType};

#[derive(Default)]
pub(super) struct Pictures {
    saved: Option<SavedYuv>,
    rendered: Option<Chroma>,
}

impl Pictures {
    pub(super) fn push(
        &mut self,
        image: Option<impl GoogleImage>,
        last: bool,
        rgb: &mut ImageRgb,
    ) -> ResultType<()> {
        let Some(image) = image else {
            return Ok(());
        };
        if let Some(saved) = self.saved.take() {
            rgb.raw = saved.raw;
        }
        if last {
            // Single packets and the last picture take the direct conversion path.
            self.rendered = Some(image.chroma());
            image.to(rgb);
        } else {
            // A later packet can be invisible. Preserve the visible planes in
            // the output allocation until a newer picture actually replaces it.
            self.saved = Some(SavedYuv::copy(&image, std::mem::take(&mut rgb.raw))?);
        }
        Ok(())
    }

    pub(super) fn finish(self, rgb: &mut ImageRgb, chroma: &mut Option<Chroma>) -> bool {
        if let Some(saved) = self.saved {
            *chroma = Some(saved.chroma);
            saved.to(rgb);
            true
        } else if let Some(format) = self.rendered {
            *chroma = Some(format);
            true
        } else {
            false
        }
    }
}

struct SavedYuv {
    w: usize,
    h: usize,
    chroma: Chroma,
    uv_width: usize,
    v_offset: usize,
    raw: Vec<u8>,
}

impl SavedYuv {
    fn copy(image: &impl GoogleImage, mut raw: Vec<u8>) -> ResultType<Self> {
        let (w, h, chroma) = (image.width(), image.height(), image.chroma());
        if w == 0 || h == 0 || w > i32::MAX as usize || h > i32::MAX as usize {
            bail!("invalid decoded size {w}x{h}");
        }
        let (uv_width, uv_height) = match chroma {
            Chroma::I420 => (w.div_ceil(2), h.div_ceil(2)),
            Chroma::I444 => (w, h),
        };
        let total = w as u64 * h as u64 + 2 * uv_width as u64 * uv_height as u64;
        if total > isize::MAX as u64 {
            bail!("decoded frame too large");
        }
        raw.try_reserve((total as usize).saturating_sub(raw.len()))?;
        raw.resize(raw.len().max(total as usize), 0);
        let stride = image.stride();
        let planes = image.planes();
        if stride.len() < 3 || planes.len() < 3 {
            bail!("missing decoded planes");
        }
        let v_offset = w * h + uv_width * uv_height;
        for (i, offset, width, height) in [
            (0, 0, w, h),
            (1, w * h, uv_width, uv_height),
            (2, v_offset, uv_width, uv_height),
        ] {
            if planes[i].is_null() || stride[i] < width as i32 {
                bail!("invalid decoded plane {i}");
            }
            // Decoder planes are still borrowed, with independent padded pitches.
            // The owned destination holds only the visible rows of each plane.
            unsafe {
                crate::CopyPlane(
                    planes[i],
                    stride[i],
                    raw[offset..].as_mut_ptr(),
                    width as _,
                    width as _,
                    height as _,
                );
            }
        }
        Ok(Self {
            w,
            h,
            chroma,
            uv_width,
            v_offset,
            raw,
        })
    }
}

impl GoogleImage for SavedYuv {
    fn width(&self) -> usize {
        self.w
    }

    fn height(&self) -> usize {
        self.h
    }

    fn chroma(&self) -> Chroma {
        self.chroma
    }

    fn stride(&self) -> Vec<i32> {
        vec![self.w as _, self.uv_width as _, self.uv_width as _]
    }

    fn planes(&self) -> Vec<*mut u8> {
        [0, self.w * self.h, self.v_offset]
            .map(|offset| self.raw[offset..].as_ptr().cast_mut())
            .to_vec()
    }
}
