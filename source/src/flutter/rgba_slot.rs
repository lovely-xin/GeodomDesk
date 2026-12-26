//! The raw FFI pointer is borrowed until next_rgba. Only the unexposed
//! replacement may be overwritten while that borrow is outstanding.
#[derive(Default, Clone)]
pub(super) struct RgbaData {
    data: Vec<u8>,
    valid: bool,
    reading: bool,
    replacement: Vec<u8>,
    waiting: bool,
}

impl RgbaData {
    // The size and the pointer are read in two separate FFI calls. Pin the
    // vector before either a resize or a second notification can replace it.
    pub(super) fn begin_read(&mut self) -> usize {
        if !self.valid || self.reading || self.data.is_empty() {
            return 0;
        }
        self.reading = true;
        self.data.len()
    }

    pub(super) fn pixels(&self) -> *const u8 {
        if self.reading {
            self.data.as_ptr()
        } else {
            std::ptr::null()
        }
    }

    pub(super) fn submit(&mut self, pixels: &mut Vec<u8>) -> bool {
        if pixels.is_empty() {
            return false;
        }
        if self.reading {
            std::mem::swap(pixels, &mut self.replacement);
            self.waiting = true;
            return false;
        }
        // A queued notification carries only the display index. Until Dart
        // reads the size, let that notification deliver the freshest pixels.
        std::mem::swap(pixels, &mut self.data);
        !std::mem::replace(&mut self.valid, true)
    }

    pub(super) fn consumed(&mut self) -> bool {
        if !std::mem::take(&mut self.reading) {
            return false;
        }
        self.valid = std::mem::take(&mut self.waiting);
        if self.valid {
            std::mem::swap(&mut self.data, &mut self.replacement);
        }
        self.valid
    }

    pub(super) fn invalidate(&mut self) {
        // Never call consumed() on behalf of a view. Its borrowed pointer
        // remains valid through a screen change until the real acknowledgement.
        self.valid = self.reading;
        self.waiting = false;
        self.replacement = Vec::new();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn published_pixels_are_pinned_and_the_final_change_survives() {
        let mut slot = RgbaData::default();
        assert!(slot.submit(&mut vec![1; 32]));
        assert_eq!(slot.begin_read(), 32);
        let first = slot.pixels();
        let mut second = vec![2; 32];
        let spare = second.as_ptr();
        assert!(!slot.submit(&mut second));
        let mut third = vec![3; 64];
        assert!(!slot.submit(&mut third));
        assert_eq!(slot.data.as_ptr(), first);
        assert_eq!(slot.data, vec![1; 32]);
        assert_eq!(third.as_ptr(), spare);
        assert!(slot.consumed());
        assert_eq!(slot.begin_read(), 64);
        assert_eq!(slot.data, vec![3; 64]);
        assert!(!slot.consumed());
        assert!(!slot.valid);
    }

    #[test]
    fn pending_notification_reads_latest_pixels_once_including_a_resize() {
        let mut slot = RgbaData::default();
        let mut first = vec![1; 256];
        let ptr = first.as_ptr();
        assert!(slot.submit(&mut first));
        let mut second = vec![2; 128];
        assert!(!slot.submit(&mut second));
        assert_eq!(second.as_ptr(), ptr);
        for value in 3..=90 {
            assert!(!slot.submit(&mut vec![value; 64]));
        }
        assert_eq!(slot.begin_read(), 64);
        assert_eq!(slot.data, [90; 64]);
        assert!(!slot.consumed());
        assert_eq!(slot.begin_read(), 0);
        assert!(slot.submit(&mut vec![91; 64]));
    }

    #[test]
    fn switches_and_missing_views_discard_only_unpublished_pixels() {
        let mut slot = RgbaData::default();
        assert!(slot.submit(&mut vec![1]));
        assert!(!slot.submit(&mut vec![2]));
        assert_eq!(slot.begin_read(), 1);
        slot.invalidate();
        assert_eq!(slot.data, [2]);
        assert!(!slot.consumed());
        assert!(slot.submit(&mut vec![3]));
        slot.invalidate();
        assert!(slot.submit(&mut vec![4]));
        assert_eq!(slot.data, [4]);
    }

    #[test]
    fn switch_between_size_and_pointer_preserves_the_borrow() {
        let mut slot = RgbaData::default();
        assert!(!slot.submit(&mut vec![]));
        assert!(slot.submit(&mut vec![7; 80]));
        assert_eq!(slot.begin_read(), 80);
        let ptr = slot.pixels();
        slot.invalidate();
        assert!(!slot.submit(&mut vec![9; 16]));
        assert_eq!(slot.begin_read(), 0);
        assert_eq!(slot.pixels(), ptr);
        assert_eq!(slot.data, [7; 80]);
        assert!(slot.consumed());
        assert!(!slot.consumed());
        assert_eq!(slot.begin_read(), 16);
        assert_eq!(slot.data, [9; 16]);
        assert!(!slot.consumed());
        assert!(slot.pixels().is_null());
    }
}
