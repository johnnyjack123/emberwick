//! Official Copilot key path ("Copilot hardware key provider").
//!
//! Once the user picks our package in Settings, the shell sends the key to a running
//! instance as a window message (the "fast path") instead of launching the protocol.
//! It finds the message number in a property on our top-level window.

use windows::Win32::Foundation::{HWND, PROPERTYKEY};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Variant::VT_UINT;
use windows::Win32::UI::Shell::PropertiesSystem::{IPropertyStore, SHGetPropertyStoreForWindow};
use windows::core::GUID;

use pilotlight_core::app::WM_COPILOT_KEY;

/// Property key the shell reads (from Microsoft's "Copilot hardware key state" sample).
const COPILOT_FASTPATH_KEY: PROPERTYKEY = PROPERTYKEY {
    fmtid: GUID::from_u128(0x38652BCA_4329_4E74_86F9_39CF29345EEA),
    pid: 2,
};

pub fn register_fast_path(hwnd: HWND) -> windows::core::Result<()> {
    // SAFETY: valid window of this thread; the PROPVARIANT holds a plain integer.
    unsafe {
        let store: IPropertyStore = SHGetPropertyStoreForWindow(hwnd)?;
        let mut value = PROPVARIANT::default();
        // Same variant type as Microsoft's sample, in case the shell checks it.
        (*value.Anonymous.Anonymous).vt = VT_UINT;
        (*value.Anonymous.Anonymous).Anonymous.uintVal = WM_COPILOT_KEY;
        store.SetValue(&COPILOT_FASTPATH_KEY, &value)?;
        store.Commit()
    }
}
