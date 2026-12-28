//! Dart calls these exports from a single worker isolate. No network API exposes this bridge.
use crate::{
    agent,
    ipc::{Action, Instance},
    native, store,
};
use anyhow::{ensure, Result};
use serde_json::Value;
use std::{
    ffi::{c_char, CString},
    ptr,
    sync::{Mutex, OnceLock},
};

fn slot() -> &'static Mutex<Option<Instance>> {
    static SLOT: OnceLock<Mutex<Option<Instance>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}
fn dispatch(input: &[u8]) -> Result<Value> {
    let action: Action = serde_json::from_slice(input)?;
    let mut current = slot()
        .lock()
        .map_err(|_| anyhow::anyhow!("请重新打开 GeodomLink"))?;
    if matches!(&action, Action::NativeList | Action::NativeClose { .. }) {
        ensure!(current.is_some(), "请先打开本机工作区");
        // Optional GeodomDesk processes can take seconds. They need no Link
        // identity data and must not block snapshots or pending approvals.
        drop(current);
        return match action {
            Action::NativeClose { mapping } => native::close(mapping),
            _ => native::list(),
        };
    }
    if current.is_none() {
        *current = Some(Instance::open(store::home()?)?);
    }
    let Some(instance) = current.as_ref() else {
        anyhow::bail!("无法启动本机协作")
    };
    instance.dispatch(action)
}

/// # Safety
/// The input buffer must be readable for len bytes until this function returns.
/// The caller releases the returned CString with geodom_link_free exactly once.
#[no_mangle]
pub unsafe extern "C" fn geodom_link_call(input: *const u8, len: usize) -> *mut c_char {
    let result = std::panic::catch_unwind(|| -> Result<Value> {
        ensure!(!input.is_null() && len > 0 && len <= 16384, "输入无效");
        // SAFETY: Dart owns this buffer for the duration of the call.
        dispatch(unsafe { std::slice::from_raw_parts(input, len) })
    })
    .unwrap_or_else(|_| Err(anyhow::anyhow!("请求异常，请刷新后重试")))
    .unwrap_or_else(agent::error);
    CString::new(result.to_string())
        .map(CString::into_raw)
        .unwrap_or(ptr::null_mut())
}

/// # Safety
/// Only pass null or a live result returned by geodom_link_call.
#[no_mangle]
pub unsafe extern "C" fn geodom_link_free(reply: *mut c_char) {
    if !reply.is_null() {
        // SAFETY: the caller transfers ownership of the original pointer here.
        drop(unsafe { CString::from_raw(reply) });
    }
}

#[no_mangle]
pub extern "C" fn geodom_link_stop() {
    let _ = std::panic::catch_unwind(|| {
        if let Ok(mut s) = slot().lock() {
            s.take();
        }
    });
}
