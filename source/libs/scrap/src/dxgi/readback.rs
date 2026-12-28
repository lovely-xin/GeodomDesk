//! Reuse the one staging surface owned by a capture device. The returned
//! pixels are borrowed by Frame until the next exclusive borrow of Capturer.
use super::*;

#[derive(Default)]
pub(super) struct Readback(Option<Surface>);

struct Surface {
    texture: ComPtr<ID3D11Texture2D>,
    view: ComPtr<IDXGISurface>,
    desc: D3D11_TEXTURE2D_DESC,
}

impl Surface {
    fn matches(&self, src: &D3D11_TEXTURE2D_DESC) -> bool {
        let dst = &self.desc;
        dst.Width == src.Width
            && dst.Height == src.Height
            && dst.Format == src.Format
            && dst.MipLevels == src.MipLevels
            && dst.ArraySize == src.ArraySize
            && dst.SampleDesc.Count == src.SampleDesc.Count
            && dst.SampleDesc.Quality == src.SampleDesc.Quality
    }

    unsafe fn new(device: *mut ID3D11Device, mut desc: D3D11_TEXTURE2D_DESC) -> io::Result<Self> {
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        desc.MiscFlags = 0;
        let mut texture = ptr::null_mut();
        wrap_hresult((*device).CreateTexture2D(&desc, ptr::null(), &mut texture))?;
        let texture = ComPtr(texture);
        (*texture.0).SetEvictionPriority(DXGI_RESOURCE_PRIORITY_MAXIMUM);
        let mut view: *mut IDXGISurface = ptr::null_mut();
        wrap_hresult(
            (*texture.0).QueryInterface(&IID_IDXGISurface, &mut view as *mut *mut _ as *mut *mut _),
        )?;
        Ok(Self {
            texture,
            view: ComPtr(view),
            desc,
        })
    }
}

impl Readback {
    // The caller unmaps the preceding frame before acquiring another one.
    pub(super) unsafe fn map(
        &mut self,
        device: *mut ID3D11Device,
        context: *mut ID3D11DeviceContext,
        src: *mut ID3D11Texture2D,
        desc: D3D11_TEXTURE2D_DESC,
    ) -> io::Result<DXGI_MAPPED_RECT> {
        if !self.0.as_ref().is_some_and(|s| s.matches(&desc)) {
            self.reset();
            self.0 = Some(Surface::new(device, desc)?);
        }
        let surface = self.0.as_ref().ok_or(io::ErrorKind::InvalidData)?;
        (*context).CopyResource(surface.texture.0 as *mut _, src as *mut _);
        let mut rect = mem::MaybeUninit::uninit();
        if let Err(err) = wrap_hresult((*surface.view.0).Map(rect.as_mut_ptr(), DXGI_MAP_READ)) {
            self.reset();
            return Err(err);
        }
        Ok(rect.assume_init())
    }

    pub(super) unsafe fn unmap(&mut self) -> io::Result<()> {
        if let Some(surface) = &self.0 {
            if let Err(err) = wrap_hresult((*surface.view.0).Unmap()) {
                self.reset();
                return Err(err);
            }
        }
        Ok(())
    }

    pub(super) fn reset(&mut self) {
        self.0 = None;
    }
}

#[cfg(test)]
mod readback_tests {
    use super::*;
    use winapi::um::d3dcommon::D3D_DRIVER_TYPE_WARP;

    #[test]
    fn frame_size_uses_the_unrotated_surface() {
        for (rotation, raw) in [
            (DXGI_MODE_ROTATION_UNSPECIFIED, (1920, 1200)),
            (DXGI_MODE_ROTATION_IDENTITY, (1920, 1200)),
            (DXGI_MODE_ROTATION_ROTATE180, (1920, 1200)),
            (DXGI_MODE_ROTATION_ROTATE90, (1200, 1920)),
            (DXGI_MODE_ROTATION_ROTATE270, (1200, 1920)),
        ] {
            let check = |size| check_frame_size(1920, 1200, rotation, size);
            assert!(check(raw).is_ok());
            for stale in [(raw.0, raw.1 - 120), (raw.0 - 1, raw.1), (raw.1, raw.0)] {
                assert_eq!(check(stale).unwrap_err().kind(), io::ErrorKind::ConnectionReset);
            }
        }
        assert!(check_frame_size(0, 0, DXGI_MODE_ROTATION_IDENTITY, (0, 0)).is_err());
    }

    // The software device needs neither an attached monitor nor a logged-in desktop.
    #[test]
    fn warp_reuses_after_unmap_and_reads_changed_pixels_after_resize() {
        unsafe {
            let mut device = ptr::null_mut();
            let mut context = ptr::null_mut();
            wrap_hresult(D3D11CreateDevice(
                ptr::null_mut(),
                D3D_DRIVER_TYPE_WARP,
                ptr::null_mut(),
                0,
                ptr::null(),
                0,
                D3D11_SDK_VERSION,
                &mut device,
                ptr::null_mut(),
                &mut context,
            ))
            .unwrap();
            let device = ComPtr(device);
            let context = ComPtr(context);
            let mut cache = Readback::default();
            let mut desc: D3D11_TEXTURE2D_DESC = mem::zeroed();
            desc.Height = 17;
            desc.MipLevels = 1;
            desc.ArraySize = 1;
            desc.SampleDesc.Count = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.Usage = D3D11_USAGE_DEFAULT;
            for width in [33u32, 55, 33] {
                desc.Width = width;
                if let Some(surface) = &cache.0 {
                    assert!(!surface.matches(&desc));
                }
                let mut last: *mut ID3D11Texture2D = ptr::null_mut();
                for color in [0x23u8, 0xc7, 0x00, 0xff] {
                    let bytes = vec![color; (4 * width * desc.Height) as usize];
                    let init = D3D11_SUBRESOURCE_DATA {
                        pSysMem: bytes.as_ptr() as *const _,
                        SysMemPitch: width * 4,
                        SysMemSlicePitch: 0,
                    };
                    let mut src = ptr::null_mut();
                    wrap_hresult((*device.0).CreateTexture2D(&desc, &init, &mut src)).unwrap();
                    let src = ComPtr(src);
                    let rect = cache.map(device.0, context.0, src.0, desc).unwrap();
                    let surface = cache.0.as_ref().unwrap();
                    if !last.is_null() {
                        assert_eq!(last, surface.texture.0);
                    }
                    last = surface.texture.0;
                    assert!(rect.Pitch >= (width * 4) as i32);
                    for y in 0..desc.Height as usize {
                        let row = slice::from_raw_parts(
                            rect.pBits.add(y * rect.Pitch as usize),
                            width as usize * 4,
                        );
                        assert!(row.iter().all(|v| *v == color));
                    }
                    cache.unmap().unwrap();
                }
            }
            cache.reset();
            assert!(cache.0.is_none());
        }
    }
}
