use std::sync::Arc;

// ImageReader can stop producing frames on an unchanged screen. A restarted
// encoder and a second viewer both need the current image on their first read.
#[derive(Default)]
pub(crate) struct VideoFrame {
    enabled: bool,
    size: Option<(usize, usize)>,
    pixels: Arc<Vec<u8>>,
    spare: Option<Arc<Vec<u8>>>,
}

impl VideoFrame {
    pub fn set_enable(&mut self, enabled: bool) {
        *self = Self {
            enabled,
            ..Self::default()
        };
    }

    pub fn publish(&mut self, data: &[u8], width: usize, height: usize, stride: usize) {
        if !self.enabled || width == 0 || height == 0 {
            return;
        }
        let Some(row) = width.checked_mul(4) else {
            return;
        };
        // Android only guarantees access through the last pixel of the last row.
        if row > stride || data.len() < row || (data.len() - row) / stride < height - 1 {
            return;
        }

        // A consumer holds its image until its next successful read. Reuse
        // the prior buffer instead of copying pixels another viewer still owns.
        if Arc::strong_count(&self.pixels) > 1 {
            self.pixels = self.spare.take().unwrap_or_default();
        }
        let pixels = Arc::make_mut(&mut self.pixels);
        pixels.clear();
        if row == stride {
            pixels.extend_from_slice(&data[..row * height]);
        } else {
            pixels.reserve(row * height);
            for line in data.chunks(stride).take(height) {
                pixels.extend_from_slice(&line[..row]);
            }
        }
        self.size = Some((width, height));
    }

    pub fn take(&mut self, dst: &mut Arc<Vec<u8>>, width: usize, height: usize) -> Option<()> {
        if self.size != Some((width, height)) || Arc::ptr_eq(dst, &self.pixels) {
            return None;
        }
        let old = std::mem::replace(dst, self.pixels.clone());
        if !old.is_empty() && Arc::strong_count(&old) == 1 {
            self.spare = Some(old);
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_row_padding_even_when_the_last_row_has_no_padding() {
        let mut frame = VideoFrame::default();
        let mut dst = Arc::default();
        frame.set_enable(true);
        frame.publish(&[1, 2, 3, 4, 0, 0, 0, 0, 5, 6, 7, 8], 1, 2, 8);
        frame.take(&mut dst, 1, 2).unwrap();
        assert_eq!(dst.as_slice(), [1, 2, 3, 4, 5, 6, 7, 8]);
        assert!(frame.take(&mut dst, 1, 2).is_none());
    }

    #[test]
    fn restarting_the_encoder_on_a_static_desktop_keeps_the_first_frame() {
        let mut frame = VideoFrame::default();
        let mut first = Arc::default();
        let mut second = Arc::default();
        frame.set_enable(true);
        frame.publish(&[1; 8], 2, 1, 8);
        frame.take(&mut first, 2, 1).unwrap();
        assert!(frame.take(&mut first, 2, 1).is_none());
        frame.take(&mut second, 2, 1).unwrap();
        assert!(Arc::ptr_eq(&first, &second));
        let old_buffer = second.as_ptr();
        frame.publish(&[2; 8], 2, 1, 8);
        frame.take(&mut first, 2, 1).unwrap();
        assert_eq!(second.as_slice(), [1; 8]);
        frame.take(&mut second, 2, 1).unwrap();
        frame.publish(&[3; 8], 2, 1, 8);
        frame.take(&mut first, 2, 1).unwrap();
        assert_eq!(first.as_ptr(), old_buffer);
        assert_eq!(first.as_slice(), [3; 8]);
        assert_eq!(second.as_slice(), [2; 8]);
    }

    #[test]
    fn only_the_current_capture_size_can_take_the_latest_complete_image() {
        let mut frame = VideoFrame::default();
        let mut dst = Arc::default();
        frame.set_enable(true);
        frame.publish(&[1; 8], 1, 2, 4);
        frame.publish(&[2; 8], 2, 1, 8);
        frame.publish(&[3; 7], 2, 1, 8);
        frame.publish(&[4; 8], 1, 2, 0);
        assert!(frame.take(&mut dst, 1, 2).is_none());
        frame.take(&mut dst, 2, 1).unwrap();
        assert_eq!(dst.as_slice(), [2; 8]);

        frame.publish(&[5; 8], 2, 1, 8);
        frame.set_enable(false);
        frame.publish(&[6; 8], 2, 1, 8);
        frame.set_enable(true);
        assert!(frame.take(&mut dst, 2, 1).is_none());
    }
}
