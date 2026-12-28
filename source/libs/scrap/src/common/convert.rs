#![allow(non_camel_case_types)]
#![allow(non_snake_case)]
#![allow(non_upper_case_globals)]
#![allow(improper_ctypes)]
#![allow(dead_code)]

include!(concat!(env!("OUT_DIR"), "/yuv_ffi.rs"));

#[cfg(not(target_os = "ios"))]
use crate::PixelBuffer;
use crate::{generate_call_macro, EncodeYuvFormat, TraitPixelBuffer};
use hbb_common::{bail, log, ResultType};

generate_call_macro!(call_yuv, false);

#[cfg(not(target_os = "ios"))]
pub fn convert_to_yuv(
    captured: &PixelBuffer,
    dst_fmt: EncodeYuvFormat,
    dst: &mut Vec<u8>,
    mid_data: &mut Vec<u8>,
) -> ResultType<()> {
    let src = captured.data();
    let src_stride = captured.stride();
    let src_pixfmt = captured.pixfmt();
    let src_width = captured.width();
    let src_height = captured.height();
    if src_width > dst_fmt.w || src_height > dst_fmt.h {
        bail!(
            "src rect > dst rect: ({src_width}, {src_height}) > ({},{})",
            dst_fmt.w,
            dst_fmt.h
        );
    }
    if src_pixfmt == crate::Pixfmt::BGRA
        || src_pixfmt == crate::Pixfmt::RGBA
        || src_pixfmt == crate::Pixfmt::RGB565LE
    {
        let stride = src_stride.first().copied().unwrap_or_default();
        if src_width == 0
            || src_height == 0
            || src_width > i32::MAX as usize / 4
            || src_height > i32::MAX as usize
            || stride > i32::MAX as usize
            || stride < src_width * src_pixfmt.bytes_per_pixel()
            || src.len() / stride < src_height
        {
            bail!(
                "invalid source layout: {src_pixfmt:?} {src_width}x{src_height}, stride {stride}"
            );
        }
    }
    let align = |x: usize| (x + 63) / 64 * 64;
    let unsupported = || {
        format!(
            "unsupported pixfmt conversion: {src_pixfmt:?} -> {:?}",
            dst_fmt.pixfmt
        )
    };

    match (src_pixfmt, dst_fmt.pixfmt) {
        (crate::Pixfmt::BGRA, crate::Pixfmt::I420)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::I420)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::I420) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_uv = dst_fmt.stride[1];
            dst.resize(dst_fmt.h * dst_stride_y * 2, 0); // waste some memory to ensure memory safety
            let dst_y = dst.as_mut_ptr();
            let dst_u = dst[dst_fmt.u..].as_mut_ptr();
            let dst_v = dst[dst_fmt.v..].as_mut_ptr();
            let f = match src_pixfmt {
                crate::Pixfmt::BGRA => ARGBToI420,
                crate::Pixfmt::RGBA => ABGRToI420,
                crate::Pixfmt::RGB565LE => RGB565ToI420,
                _ => bail!(unsupported()),
            };
            call_yuv!(f(
                src.as_ptr(),
                src_stride[0] as _,
                dst_y,
                dst_stride_y as _,
                dst_u,
                dst_stride_uv as _,
                dst_v,
                dst_stride_uv as _,
                src_width as _,
                src_height as _,
            ));
        }
        (crate::Pixfmt::BGRA, crate::Pixfmt::NV12)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::NV12)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::NV12) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_uv = dst_fmt.stride[1];
            dst.resize(
                align(dst_fmt.h) * (align(dst_stride_y) + align(dst_stride_uv / 2)),
                0,
            );
            let dst_y = dst.as_mut_ptr();
            let dst_uv = dst[dst_fmt.u..].as_mut_ptr();
            let (input, input_stride) = match src_pixfmt {
                crate::Pixfmt::BGRA => (src.as_ptr(), src_stride[0]),
                crate::Pixfmt::RGBA => (src.as_ptr(), src_stride[0]),
                crate::Pixfmt::RGB565LE => {
                    let mid_stride = src_width * 4;
                    mid_data.resize(mid_stride * src_height, 0);
                    call_yuv!(RGB565ToARGB(
                        src.as_ptr(),
                        src_stride[0] as _,
                        mid_data.as_mut_ptr(),
                        mid_stride as _,
                        src_width as _,
                        src_height as _,
                    ));
                    (mid_data.as_ptr(), mid_stride)
                }
                _ => bail!(unsupported()),
            };
            let f = match src_pixfmt {
                crate::Pixfmt::BGRA => ARGBToNV12,
                crate::Pixfmt::RGBA => ABGRToNV12,
                crate::Pixfmt::RGB565LE => ARGBToNV12,
                _ => bail!(unsupported()),
            };
            call_yuv!(f(
                input,
                input_stride as _,
                dst_y,
                dst_stride_y as _,
                dst_uv,
                dst_stride_uv as _,
                src_width as _,
                src_height as _,
            ));
        }
        (crate::Pixfmt::BGRA, crate::Pixfmt::I444)
        | (crate::Pixfmt::RGBA, crate::Pixfmt::I444)
        | (crate::Pixfmt::RGB565LE, crate::Pixfmt::I444) => {
            let dst_stride_y = dst_fmt.stride[0];
            let dst_stride_u = dst_fmt.stride[1];
            let dst_stride_v = dst_fmt.stride[2];
            dst.resize(
                align(dst_fmt.h)
                    * (align(dst_stride_y) + align(dst_stride_u) + align(dst_stride_v)),
                0,
            );
            let mut write_rows =
                |ptr: *const u8, stride: usize, row: usize, height: usize| -> ResultType<()> {
                    call_yuv!(ARGBToI444(
                        ptr,
                        stride as _,
                        dst[row * dst_stride_y..].as_mut_ptr(),
                        dst_stride_y as _,
                        dst[dst_fmt.u + row * dst_stride_u..].as_mut_ptr(),
                        dst_stride_u as _,
                        dst[dst_fmt.v + row * dst_stride_v..].as_mut_ptr(),
                        dst_stride_v as _,
                        src_width as _,
                        height as _,
                    ));
                    Ok(())
                };
            if src_pixfmt == crate::Pixfmt::BGRA {
                return write_rows(src.as_ptr(), src_stride[0], 0, src_height);
            }
            // Consume the intermediate ARGB rows while they are still hot.
            let prepare = if src_pixfmt == crate::Pixfmt::RGBA {
                ABGRToARGB
            } else {
                RGB565ToARGB
            };
            let rows = src_height.min(16);
            let mid_stride = src_width * 4;
            mid_data.resize(mid_stride * rows, 0);
            for row in (0..src_height).step_by(rows) {
                let height = rows.min(src_height - row);
                call_yuv!(prepare(
                    src[row * src_stride[0]..].as_ptr(),
                    src_stride[0] as _,
                    mid_data.as_mut_ptr(),
                    mid_stride as _,
                    src_width as _,
                    height as _,
                ));
                write_rows(mid_data.as_ptr(), mid_stride, row, height)?;
            }
        }
        _ => {
            bail!(unsupported());
        }
    }
    Ok(())
}

#[cfg(not(target_os = "ios"))]
pub fn convert(
    captured: &impl TraitPixelBuffer,
    pixfmt: crate::Pixfmt,
    dst: &mut Vec<u8>,
) -> ResultType<()> {
    use crate::Pixfmt::{BGRA, RGB565LE, RGBA};
    if captured.pixfmt() == pixfmt && !matches!(pixfmt, BGRA | RGBA) {
        dst.extend_from_slice(captured.data());
        return Ok(());
    }

    let src = captured.data();
    let src_pixfmt = captured.pixfmt();
    if !matches!(pixfmt, BGRA | RGBA) || !matches!(src_pixfmt, BGRA | RGBA | RGB565LE) {
        bail!("unsupported pixfmt conversion: {src_pixfmt:?} -> {pixfmt:?}");
    }
    let (w, h) = (captured.width(), captured.height());
    let stride = captured.stride().first().copied().unwrap_or_default();
    // The PNG writer consumes tightly packed rows, even when the source has padding.
    if w == 0
        || h == 0
        || w > i32::MAX as usize / 4
        || h > i32::MAX as usize
        || stride > i32::MAX as usize
        || stride < w * src_pixfmt.bytes_per_pixel()
        || src.len() / stride < h
    {
        bail!("invalid source layout: {src_pixfmt:?} {w}x{h}, stride {stride}");
    }
    let row = w * 4;
    let Some(len) = row.checked_mul(h).filter(|&n| n <= isize::MAX as usize) else {
        bail!("image too large");
    };
    dst.resize(len, 0);
    if src_pixfmt == pixfmt {
        for (input, output) in src.chunks_exact(stride).zip(dst.chunks_exact_mut(row)) {
            output.copy_from_slice(&input[..row]);
        }
    } else if src_pixfmt == RGB565LE {
        call_yuv!(RGB565ToARGB(
            src.as_ptr(),
            stride as _,
            dst.as_mut_ptr(),
            row as _,
            w as _,
            h as _,
        ));
        if pixfmt == RGBA {
            for pixel in dst.chunks_exact_mut(4) {
                pixel.swap(0, 2);
            }
        }
    } else {
        call_yuv!(ABGRToARGB(
            src.as_ptr(),
            stride as _,
            dst.as_mut_ptr(),
            row as _,
            w as _,
            h as _,
        ));
    }
    Ok(())
}
