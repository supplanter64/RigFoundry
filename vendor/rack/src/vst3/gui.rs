#![cfg(any(target_os = "macos", target_os = "linux"))]

use super::ffi;
use super::util::map_error;
use crate::{Error, Result};
use std::ffi::CString;
use std::marker::PhantomData;

/// Floating macOS Cocoa NSWindow hosting a VST3 plugin's native IPlugView editor.
/// All methods must be called on the macOS main thread.
pub struct Vst3Gui {
    handle: *mut ffi::RackVST3Gui,
    _not_sync: PhantomData<*mut ()>,
}

unsafe impl Send for Vst3Gui {}

impl Vst3Gui {
    pub(crate) unsafe fn from_raw(handle: *mut ffi::RackVST3Gui) -> Self {
        Self {
            handle,
            _not_sync: PhantomData,
        }
    }

    pub fn show_window(&self, title: Option<&str>) -> Result<()> {
        let c_title = title.and_then(|t| CString::new(t).ok());
        let ptr = c_title.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null());
        let rc = unsafe { ffi::rack_vst3_gui_show_window(self.handle, ptr) };
        if rc != ffi::RACK_VST3_OK {
            return Err(map_error(rc));
        }
        Ok(())
    }

    pub fn hide_window(&self) -> Result<()> {
        let rc = unsafe { ffi::rack_vst3_gui_hide_window(self.handle) };
        if rc != ffi::RACK_VST3_OK {
            return Err(map_error(rc));
        }
        Ok(())
    }

    pub fn is_visible(&self) -> bool {
        if self.handle.is_null() {
            return false;
        }
        unsafe { ffi::rack_vst3_gui_is_visible(self.handle) != 0 }
    }

    #[cfg(target_os = "macos")]
    pub fn inspect(&self) -> crate::au::ffi::RackGuiInspect {
        let mut info = crate::au::ffi::RackGuiInspect::default();
        unsafe {
            let _ = ffi::rack_vst3_gui_inspect(self.handle, &mut info);
        }
        info
    }
}

impl Drop for Vst3Gui {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { ffi::rack_vst3_gui_destroy(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

pub(crate) fn create_vst3_gui(plugin: *mut ffi::RackVST3Plugin) -> Result<Vst3Gui> {
    let raw = unsafe { ffi::rack_vst3_gui_create(plugin) };
    if raw.is_null() {
        return Err(Error::Other(
            "VST3 plugin did not provide a native editor window (or X11 display is unavailable)".into(),
        ));
    }
    Ok(unsafe { Vst3Gui::from_raw(raw) })
}
