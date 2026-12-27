//! Minimal copy-only Windows OLE Drag-Out (`P2-05` / `FR-12`) using `DoDragDrop`.
//! Offers `CF_UNICODETEXT` for text clips and `CF_HDROP` for staged image/file exports.
//! Strictly `DROPEFFECT_COPY` only; never exposes internal history DB or media paths.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};

use windows_sys::Win32::Foundation::{
    DRAGDROP_S_CANCEL, DRAGDROP_S_DROP, DRAGDROP_S_USEDEFAULTCURSORS, DV_E_FORMATETC,
    E_NOINTERFACE, E_NOTIMPL, GlobalFree, S_FALSE, S_OK,
};
use windows_sys::Win32::System::Com::{
    DVASPECT_CONTENT, FORMATETC, STGMEDIUM, STGMEDIUM_0, TYMED_HGLOBAL,
};
use windows_sys::Win32::System::DataExchange::RegisterClipboardFormatW;
use windows_sys::Win32::System::Memory::{GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalUnlock};
use windows_sys::Win32::System::Ole::{
    DROPEFFECT_COPY, DoDragDrop, OleInitialize, OleUninitialize,
};
use windows_sys::Win32::UI::Shell::SHCreateStdEnumFmtEtc;
use windows_sys::core::{GUID, HRESULT, w};

const CF_UNICODETEXT: u16 = 13;
const CF_HDROP: u16 = 15;
const MAX_DRAG_PNG_BYTES: u64 = 12 * 1024 * 1024;
const MK_LBUTTON: u32 = 0x0001;

const IID_IUNKNOWN: GUID = GUID {
    data1: 0x0000_0000,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDROPSOURCE: GUID = GUID {
    data1: 0x0000_0121,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};
const IID_IDATAOBJECT: GUID = GUID {
    data1: 0x0000_010E,
    data2: 0x0000,
    data3: 0x0000,
    data4: [0xC0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x46],
};

fn guid_eq(a: &GUID, b: &GUID) -> bool {
    a.data1 == b.data1 && a.data2 == b.data2 && a.data3 == b.data3 && a.data4 == b.data4
}

fn alloc_hglobal(bytes: &[u8]) -> *mut c_void {
    let hmem = unsafe { GlobalAlloc(GMEM_MOVEABLE, bytes.len()) };
    if hmem.is_null() {
        return null_mut();
    }
    let ptr = unsafe { GlobalLock(hmem) };
    if ptr.is_null() {
        unsafe { GlobalFree(hmem) };
        return null_mut();
    }
    unsafe {
        std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr.cast::<u8>(), bytes.len());
        GlobalUnlock(hmem);
    }
    hmem
}

fn build_hdrop_bytes(file_path: &str) -> Vec<u8> {
    // Win32 DROPFILES header (20 bytes) + UTF-16 path + double NUL.
    let mut wide: Vec<u16> = file_path.encode_utf16().collect();
    wide.push(0);
    wide.push(0);
    let mut out = Vec::with_capacity(20 + wide.len() * 2);
    out.extend_from_slice(&20u32.to_le_bytes()); // pFiles
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.x
    out.extend_from_slice(&0i32.to_le_bytes()); // pt.y
    out.extend_from_slice(&0u32.to_le_bytes()); // fNC
    out.extend_from_slice(&1u32.to_le_bytes()); // fWide = TRUE
    for u in wide {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

fn build_utf16_bytes(text: &str) -> Vec<u8> {
    let mut wide: Vec<u16> = text.encode_utf16().collect();
    wide.push(0);
    let mut out = Vec::with_capacity(wide.len() * 2);
    for u in wide {
        out.extend_from_slice(&u.to_le_bytes());
    }
    out
}

// Minimal COM IDropSource.

#[repr(C)]
struct DropSourceVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    query_continue_drag: unsafe extern "system" fn(*mut c_void, i32, u32) -> HRESULT,
    give_feedback: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
}

#[repr(C)]
struct DropSourceObj {
    vtbl: *const DropSourceVtbl,
    refs: AtomicU32,
}

static DROP_SOURCE_VTBL: DropSourceVtbl = DropSourceVtbl {
    query_interface: ds_qi,
    add_ref: ds_add_ref,
    release: ds_release,
    query_continue_drag: ds_query_continue,
    give_feedback: ds_give_feedback,
};

unsafe extern "system" fn ds_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_NOINTERFACE;
    }
    let iid = unsafe { &*riid };
    if guid_eq(iid, &IID_IUNKNOWN) || guid_eq(iid, &IID_IDROPSOURCE) {
        unsafe { *ppv = this };
        unsafe { ds_add_ref(this) };
        S_OK
    } else {
        unsafe { *ppv = null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn ds_add_ref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const DropSourceObj) };
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn ds_release(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const DropSourceObj) };
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this as *mut DropSourceObj) });
        0
    } else {
        prev - 1
    }
}

unsafe extern "system" fn ds_query_continue(
    _this: *mut c_void,
    escape_pressed: i32,
    key_state: u32,
) -> HRESULT {
    if escape_pressed != 0 {
        return DRAGDROP_S_CANCEL;
    }
    if (key_state & MK_LBUTTON) == 0 {
        return DRAGDROP_S_DROP;
    }
    S_OK
}

unsafe extern "system" fn ds_give_feedback(_this: *mut c_void, _effect: u32) -> HRESULT {
    DRAGDROP_S_USEDEFAULTCURSORS
}

// Minimal COM IDataObject.

#[repr(C)]
struct DataObjectVtbl {
    query_interface:
        unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
    add_ref: unsafe extern "system" fn(*mut c_void) -> u32,
    release: unsafe extern "system" fn(*mut c_void) -> u32,
    get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    get_data_here:
        unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut STGMEDIUM) -> HRESULT,
    query_get_data: unsafe extern "system" fn(*mut c_void, *const FORMATETC) -> HRESULT,
    get_canonical_format_etc:
        unsafe extern "system" fn(*mut c_void, *const FORMATETC, *mut FORMATETC) -> HRESULT,
    set_data:
        unsafe extern "system" fn(*mut c_void, *const FORMATETC, *const STGMEDIUM, i32) -> HRESULT,
    enum_format_etc: unsafe extern "system" fn(*mut c_void, u32, *mut *mut c_void) -> HRESULT,
    d_advise: unsafe extern "system" fn(
        *mut c_void,
        *const FORMATETC,
        u32,
        *mut c_void,
        *mut u32,
    ) -> HRESULT,
    d_unadvise: unsafe extern "system" fn(*mut c_void, u32) -> HRESULT,
    enum_d_advise: unsafe extern "system" fn(*mut c_void, *mut *mut c_void) -> HRESULT,
}

#[repr(C)]
struct DataObjectObj {
    vtbl: *const DataObjectVtbl,
    refs: AtomicU32,
    text_utf16: Option<Vec<u8>>,
    hdrop_bytes: Option<Vec<u8>>,
    png_format: u16,
    png_bytes: Option<Vec<u8>>,
}

static DATA_OBJECT_VTBL: DataObjectVtbl = DataObjectVtbl {
    query_interface: do_qi,
    add_ref: do_add_ref,
    release: do_release,
    get_data: do_get_data,
    get_data_here: do_not_impl_2,
    query_get_data: do_query_get_data,
    get_canonical_format_etc: do_not_impl_canonical,
    set_data: do_not_impl_set,
    enum_format_etc: do_enum_format_etc,
    d_advise: do_not_impl_advise,
    d_unadvise: do_not_impl_unadvise,
    enum_d_advise: do_not_impl_enum_advise,
};

unsafe extern "system" fn do_qi(
    this: *mut c_void,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    if riid.is_null() || ppv.is_null() {
        return E_NOINTERFACE;
    }
    let iid = unsafe { &*riid };
    if guid_eq(iid, &IID_IUNKNOWN) || guid_eq(iid, &IID_IDATAOBJECT) {
        unsafe { *ppv = this };
        unsafe { do_add_ref(this) };
        S_OK
    } else {
        unsafe { *ppv = null_mut() };
        E_NOINTERFACE
    }
}

unsafe extern "system" fn do_add_ref(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const DataObjectObj) };
    obj.refs.fetch_add(1, Ordering::Relaxed) + 1
}

unsafe extern "system" fn do_release(this: *mut c_void) -> u32 {
    let obj = unsafe { &*(this as *const DataObjectObj) };
    let prev = obj.refs.fetch_sub(1, Ordering::Release);
    if prev == 1 {
        std::sync::atomic::fence(Ordering::Acquire);
        drop(unsafe { Box::from_raw(this as *mut DataObjectObj) });
        0
    } else {
        prev - 1
    }
}

fn match_format<'a>(obj: &'a DataObjectObj, fmt: &FORMATETC) -> Option<&'a [u8]> {
    if (fmt.tymed & TYMED_HGLOBAL as u32) == 0 || fmt.dwAspect != DVASPECT_CONTENT {
        return None;
    }
    if fmt.cfFormat == CF_UNICODETEXT {
        return obj.text_utf16.as_deref();
    }
    if fmt.cfFormat == CF_HDROP {
        return obj.hdrop_bytes.as_deref();
    }
    if obj.png_format != 0 && fmt.cfFormat == obj.png_format {
        return obj.png_bytes.as_deref();
    }
    None
}

unsafe extern "system" fn do_query_get_data(this: *mut c_void, fmt: *const FORMATETC) -> HRESULT {
    if fmt.is_null() {
        return DV_E_FORMATETC;
    }
    let obj = unsafe { &*(this as *const DataObjectObj) };
    if match_format(obj, unsafe { &*fmt }).is_some() {
        S_OK
    } else {
        DV_E_FORMATETC
    }
}

unsafe extern "system" fn do_get_data(
    this: *mut c_void,
    fmt: *const FORMATETC,
    medium: *mut STGMEDIUM,
) -> HRESULT {
    if fmt.is_null() || medium.is_null() {
        return DV_E_FORMATETC;
    }
    let obj = unsafe { &*(this as *const DataObjectObj) };
    let Some(bytes) = match_format(obj, unsafe { &*fmt }) else {
        return DV_E_FORMATETC;
    };
    let hmem = alloc_hglobal(bytes);
    if hmem.is_null() {
        return DV_E_FORMATETC;
    }
    unsafe {
        *medium = STGMEDIUM {
            tymed: TYMED_HGLOBAL as u32,
            u: STGMEDIUM_0 { hGlobal: hmem },
            pUnkForRelease: null_mut(),
        };
    }
    S_OK
}

unsafe extern "system" fn do_enum_format_etc(
    this: *mut c_void,
    direction: u32,
    ppenum: *mut *mut c_void,
) -> HRESULT {
    if direction != 1 /* DATADIR_GET */ || ppenum.is_null() {
        return E_NOTIMPL;
    }
    let obj = unsafe { &*(this as *const DataObjectObj) };
    let mut fmts: Vec<FORMATETC> = Vec::new();
    if obj.hdrop_bytes.is_some() {
        fmts.push(FORMATETC {
            cfFormat: CF_HDROP,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        });
    }
    if obj.png_format != 0 && obj.png_bytes.is_some() {
        fmts.push(FORMATETC {
            cfFormat: obj.png_format,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        });
    }
    if obj.text_utf16.is_some() {
        fmts.push(FORMATETC {
            cfFormat: CF_UNICODETEXT,
            ptd: null_mut(),
            dwAspect: DVASPECT_CONTENT,
            lindex: -1,
            tymed: TYMED_HGLOBAL as u32,
        });
    }
    unsafe { SHCreateStdEnumFmtEtc(fmts.len() as u32, fmts.as_ptr(), ppenum.cast()) }
}

unsafe extern "system" fn do_not_impl_2(
    _this: *mut c_void,
    _fmt: *const FORMATETC,
    _m: *mut STGMEDIUM,
) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn do_not_impl_canonical(
    _this: *mut c_void,
    _in_f: *const FORMATETC,
    _out_f: *mut FORMATETC,
) -> HRESULT {
    S_FALSE
}
unsafe extern "system" fn do_not_impl_set(
    _this: *mut c_void,
    _fmt: *const FORMATETC,
    _m: *const STGMEDIUM,
    _rel: i32,
) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn do_not_impl_advise(
    _this: *mut c_void,
    _fmt: *const FORMATETC,
    _advf: u32,
    _sink: *mut c_void,
    _conn: *mut u32,
) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn do_not_impl_unadvise(_this: *mut c_void, _conn: u32) -> HRESULT {
    E_NOTIMPL
}
unsafe extern "system" fn do_not_impl_enum_advise(
    _this: *mut c_void,
    _ppenum: *mut *mut c_void,
) -> HRESULT {
    E_NOTIMPL
}

/// Runs a synchronous copy-only Windows OLE drag-and-drop operation (`DROPEFFECT_COPY`).
/// Returns `true` if dropped onto a target, `false` if cancelled or rejected.
pub fn run_copy_only_drag(text: Option<&str>, file_path: Option<&str>) -> bool {
    if text.is_none() && file_path.is_none() {
        return false;
    }
    struct OleGuard(bool);
    impl Drop for OleGuard {
        fn drop(&mut self) {
            if self.0 {
                unsafe { OleUninitialize() };
            }
        }
    }
    let hr_ole = unsafe { OleInitialize(null()) };
    let _ole = OleGuard(hr_ole == 0 || hr_ole == 1);
    let png_format = unsafe { RegisterClipboardFormatW(w!("PNG")) } as u16;
    let png_bytes = file_path.and_then(|p| {
        if !p.to_ascii_lowercase().ends_with(".png") {
            return None;
        }
        let meta = std::fs::metadata(p).ok()?;
        if meta.len() == 0 || meta.len() > MAX_DRAG_PNG_BYTES {
            return None;
        }
        std::fs::read(p).ok()
    });
    let data_obj = Box::into_raw(Box::new(DataObjectObj {
        vtbl: &DATA_OBJECT_VTBL,
        refs: AtomicU32::new(1),
        text_utf16: text.map(build_utf16_bytes),
        hdrop_bytes: file_path.map(build_hdrop_bytes),
        png_format,
        png_bytes,
    })) as *mut c_void;

    let drop_src = Box::into_raw(Box::new(DropSourceObj {
        vtbl: &DROP_SOURCE_VTBL,
        refs: AtomicU32::new(1),
    })) as *mut c_void;

    let mut effect = 0u32;
    let hr = unsafe { DoDragDrop(data_obj, drop_src, DROPEFFECT_COPY, &mut effect) };

    unsafe {
        do_release(data_obj);
        ds_release(drop_src);
    }
    hr == DRAGDROP_S_DROP && (effect & DROPEFFECT_COPY) != 0
}
