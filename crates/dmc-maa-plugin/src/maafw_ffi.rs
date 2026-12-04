use std::ffi::{CStr, c_char, c_void};
use std::ptr;
use std::sync::OnceLock;

use serde_json::Value;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::core::{PCSTR, w};

use crate::protocol::{MaaActionDetail, MaaRecognitionDetail};

type MaaBool = u8;
type MaaId = i64;
type MaaSize = u64;

type FnContextGetTasker = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type FnTaskerGetController = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type FnTaskerGetRecognitionDetail = unsafe extern "C" fn(
    *const c_void, // tasker
    MaaId,         // reco_id
    *mut c_void,   // node_name (MaaStringBuffer*)
    *mut c_void,   // algorithm (MaaStringBuffer*)
    *mut MaaBool,  // hit
    *mut c_void,   // box (MaaRect*)
    *mut c_void,   // detail_json (MaaStringBuffer*)
    *mut c_void,   // raw (MaaImageBuffer*)
    *mut c_void,   // draws (MaaImageListBuffer*)
) -> MaaBool;
type FnTaskerGetActionDetail = unsafe extern "C" fn(
    *const c_void, // tasker
    MaaId,         // action_id
    *mut c_void,   // node_name
    *mut c_void,   // action
    *mut c_void,   // box (MaaRect*)
    *mut MaaBool,  // success
    *mut c_void,   // detail_json
) -> MaaBool;
type FnControllerCachedImage = unsafe extern "C" fn(*const c_void, *mut c_void) -> MaaBool;

type FnStringBufferCreate = unsafe extern "C" fn() -> *mut c_void;
type FnStringBufferDestroy = unsafe extern "C" fn(*mut c_void);
type FnStringBufferGet = unsafe extern "C" fn(*const c_void) -> *const c_char;
type FnStringBufferSize = unsafe extern "C" fn(*const c_void) -> MaaSize;

type FnImageBufferCreate = unsafe extern "C" fn() -> *mut c_void;
type FnImageBufferDestroy = unsafe extern "C" fn(*mut c_void);
type FnImageBufferIsEmpty = unsafe extern "C" fn(*const c_void) -> MaaBool;
type FnImageBufferGetRawData = unsafe extern "C" fn(*const c_void) -> *mut c_void;
type FnImageBufferWidth = unsafe extern "C" fn(*const c_void) -> i32;
type FnImageBufferHeight = unsafe extern "C" fn(*const c_void) -> i32;
type FnImageBufferChannels = unsafe extern "C" fn(*const c_void) -> i32;
type FnImageBufferType = unsafe extern "C" fn(*const c_void) -> i32;

type FnRectCreate = unsafe extern "C" fn() -> *mut c_void;
type FnRectDestroy = unsafe extern "C" fn(*mut c_void);
type FnRectGet = unsafe extern "C" fn(*const c_void) -> i32;

/// Dynamically resolved function pointers into the host's already-loaded `MaaFramework.dll`.
/// Never links against `MaaFramework.lib` and never calls `MaaControllerPostScreencap`.
pub struct MaaFwApi {
    context_get_tasker: FnContextGetTasker,
    tasker_get_controller: FnTaskerGetController,
    tasker_get_reco_detail: FnTaskerGetRecognitionDetail,
    tasker_get_action_detail: Option<FnTaskerGetActionDetail>,
    controller_cached_image: FnControllerCachedImage,

    str_create: FnStringBufferCreate,
    str_destroy: FnStringBufferDestroy,
    str_get: FnStringBufferGet,
    str_size: FnStringBufferSize,

    img_create: FnImageBufferCreate,
    img_destroy: FnImageBufferDestroy,
    img_is_empty: FnImageBufferIsEmpty,
    img_raw_data: FnImageBufferGetRawData,
    img_width: FnImageBufferWidth,
    img_height: FnImageBufferHeight,
    img_channels: FnImageBufferChannels,
    img_type: FnImageBufferType,

    rect_create: FnRectCreate,
    rect_destroy: FnRectDestroy,
    rect_x: FnRectGet,
    rect_y: FnRectGet,
    rect_w: FnRectGet,
    rect_h: FnRectGet,
}

unsafe impl Send for MaaFwApi {}
unsafe impl Sync for MaaFwApi {}

static MAAF_API: OnceLock<Option<MaaFwApi>> = OnceLock::new();

macro_rules! load_sym {
    ($module:expr, $name:literal, $ty:ty) => {{
        let sym = unsafe { GetProcAddress($module, PCSTR::from_raw(concat!($name, "\0").as_ptr())) };
        sym.map(|p| unsafe { std::mem::transmute::<_, $ty>(p) })
    }};
}

impl MaaFwApi {
    /// Lazily resolves symbols from `MaaFramework.dll` inside the current host process.
    /// Returns `None` if `MaaFramework.dll` is not loaded (e.g. unit tests outside MaaEnd).
    pub fn get() -> Option<&'static Self> {
        MAAF_API.get_or_init(Self::resolve).as_ref()
    }

    fn resolve() -> Option<Self> {
        let module = unsafe { GetModuleHandleW(w!("MaaFramework.dll")) }.ok()?;
        Some(Self {
            context_get_tasker: load_sym!(module, "MaaContextGetTasker", FnContextGetTasker)?,
            tasker_get_controller: load_sym!(
                module,
                "MaaTaskerGetController",
                FnTaskerGetController
            )?,
            tasker_get_reco_detail: load_sym!(
                module,
                "MaaTaskerGetRecognitionDetail",
                FnTaskerGetRecognitionDetail
            )?,
            tasker_get_action_detail: load_sym!(
                module,
                "MaaTaskerGetActionDetail",
                FnTaskerGetActionDetail
            ),
            controller_cached_image: load_sym!(
                module,
                "MaaControllerCachedImage",
                FnControllerCachedImage
            )?,

            str_create: load_sym!(module, "MaaStringBufferCreate", FnStringBufferCreate)?,
            str_destroy: load_sym!(module, "MaaStringBufferDestroy", FnStringBufferDestroy)?,
            str_get: load_sym!(module, "MaaStringBufferGet", FnStringBufferGet)?,
            str_size: load_sym!(module, "MaaStringBufferSize", FnStringBufferSize)?,

            img_create: load_sym!(module, "MaaImageBufferCreate", FnImageBufferCreate)?,
            img_destroy: load_sym!(module, "MaaImageBufferDestroy", FnImageBufferDestroy)?,
            img_is_empty: load_sym!(module, "MaaImageBufferIsEmpty", FnImageBufferIsEmpty)?,
            img_raw_data: load_sym!(
                module,
                "MaaImageBufferGetRawData",
                FnImageBufferGetRawData
            )?,
            img_width: load_sym!(module, "MaaImageBufferWidth", FnImageBufferWidth)?,
            img_height: load_sym!(module, "MaaImageBufferHeight", FnImageBufferHeight)?,
            img_channels: load_sym!(module, "MaaImageBufferChannels", FnImageBufferChannels)?,
            img_type: load_sym!(module, "MaaImageBufferType", FnImageBufferType)?,

            rect_create: load_sym!(module, "MaaRectCreate", FnRectCreate)?,
            rect_destroy: load_sym!(module, "MaaRectDestroy", FnRectDestroy)?,
            rect_x: load_sym!(module, "MaaRectGetX", FnRectGet)?,
            rect_y: load_sym!(module, "MaaRectGetY", FnRectGet)?,
            rect_w: load_sym!(module, "MaaRectGetW", FnRectGet)?,
            rect_h: load_sym!(module, "MaaRectGetH", FnRectGet)?,
        })
    }

    /// # Safety
    /// `ctx` must be a valid `MaaContext*` borrowed during a MaaFramework callback, or null.
    pub unsafe fn context_get_tasker(&self, ctx: *const c_void) -> *mut c_void {
        if ctx.is_null() {
            return ptr::null_mut();
        }
        unsafe { (self.context_get_tasker)(ctx) }
    }

    /// # Safety
    /// `tasker` must be a valid `MaaTasker*` borrowed during a MaaFramework callback, or null.
    pub unsafe fn tasker_get_controller(&self, tasker: *const c_void) -> *mut c_void {
        if tasker.is_null() {
            return ptr::null_mut();
        }
        unsafe { (self.tasker_get_controller)(tasker) }
    }

    unsafe fn read_string_buffer(&self, buf: *const c_void) -> String {
        if buf.is_null() {
            return String::new();
        }
        let ptr = unsafe { (self.str_get)(buf) };
        let len = unsafe { (self.str_size)(buf) } as usize;
        if ptr.is_null() || len == 0 {
            return String::new();
        }
        let bytes = unsafe { std::slice::from_raw_parts(ptr as *const u8, len) };
        String::from_utf8_lossy(bytes).into_owned()
    }

    /// # Safety
    /// `tasker` must be a valid `MaaTasker*` borrowed during a MaaFramework callback, or null.
    pub unsafe fn get_recognition_detail(
        &self,
        tasker: *const c_void,
        reco_id: i64,
    ) -> Option<MaaRecognitionDetail> {
        if tasker.is_null() || reco_id == 0 {
            return None;
        }
        let node_name = StringBufGuard::new(self)?;
        let algorithm = StringBufGuard::new(self)?;
        let detail_json = StringBufGuard::new(self)?;
        let rect = RectGuard::new(self)?;
        let mut hit: MaaBool = 0;

        let ok = unsafe {
            (self.tasker_get_reco_detail)(
                tasker,
                reco_id,
                node_name.ptr,
                algorithm.ptr,
                &mut hit,
                rect.ptr,
                detail_json.ptr,
                ptr::null_mut(),
                ptr::null_mut(),
            )
        };
        if ok == 0 {
            return None;
        }

        let name_str = unsafe { self.read_string_buffer(node_name.ptr) };
        let algo_str = unsafe { self.read_string_buffer(algorithm.ptr) };
        let detail_str = unsafe { self.read_string_buffer(detail_json.ptr) };
        let detail_val = serde_json::from_str::<Value>(&detail_str).unwrap_or(Value::Null);
        let r = unsafe {
            [
                (self.rect_x)(rect.ptr),
                (self.rect_y)(rect.ptr),
                (self.rect_w)(rect.ptr),
                (self.rect_h)(rect.ptr),
            ]
        };

        Some(MaaRecognitionDetail {
            reco_id,
            node_name: name_str,
            algorithm: algo_str,
            hit: hit != 0,
            rect: r,
            detail: detail_val,
        })
    }

    /// # Safety
    /// `tasker` must be a valid `MaaTasker*` borrowed during a MaaFramework callback, or null.
    pub unsafe fn get_action_detail(
        &self,
        tasker: *const c_void,
        action_id: i64,
    ) -> Option<MaaActionDetail> {
        let func = self.tasker_get_action_detail?;
        if tasker.is_null() || action_id == 0 {
            return None;
        }
        let node_name = StringBufGuard::new(self)?;
        let action = StringBufGuard::new(self)?;
        let detail_json = StringBufGuard::new(self)?;
        let rect = RectGuard::new(self)?;
        let mut success: MaaBool = 0;

        let ok = unsafe {
            func(
                tasker,
                action_id,
                node_name.ptr,
                action.ptr,
                rect.ptr,
                &mut success,
                detail_json.ptr,
            )
        };
        if ok == 0 {
            return None;
        }

        let name_str = unsafe { self.read_string_buffer(node_name.ptr) };
        let act_str = unsafe { self.read_string_buffer(action.ptr) };
        let detail_str = unsafe { self.read_string_buffer(detail_json.ptr) };
        let detail_val = serde_json::from_str::<Value>(&detail_str).unwrap_or(Value::Null);
        let r = unsafe {
            [
                (self.rect_x)(rect.ptr),
                (self.rect_y)(rect.ptr),
                (self.rect_w)(rect.ptr),
                (self.rect_h)(rect.ptr),
            ]
        };

        Some(MaaActionDetail {
            action_id,
            node_name: name_str,
            action: act_str,
            success: success != 0,
            rect: r,
            detail: detail_val,
        })
    }

    /// Reads the controller's in-memory cached screenshot WITHOUT triggering a new screencap.
    /// Passes a borrowed slice to `visitor` so there is no extra intermediate `Vec<u8>` copy.
    ///
    /// # Safety
    /// `ctrl` must be a valid `MaaController*` borrowed during a MaaFramework callback, or null.
    pub unsafe fn with_cached_image<R>(
        &self,
        ctrl: *const c_void,
        visitor: impl FnOnce(&[u8], u32, u32, u32, i32) -> R,
    ) -> Option<R> {
        if ctrl.is_null() {
            return None;
        }
        let img = ImageBufGuard::new(self)?;
        let ok = unsafe { (self.controller_cached_image)(ctrl, img.ptr) };
        if ok == 0 {
            return None;
        }
        if unsafe { (self.img_is_empty)(img.ptr) } != 0 {
            return None;
        }

        let w = unsafe { (self.img_width)(img.ptr) };
        let h = unsafe { (self.img_height)(img.ptr) };
        let ch = unsafe { (self.img_channels)(img.ptr) };
        let cv_type = unsafe { (self.img_type)(img.ptr) };
        let raw_ptr = unsafe { (self.img_raw_data)(img.ptr) };
        if raw_ptr.is_null() || w <= 0 || h <= 0 || ch <= 0 {
            return None;
        }

        // OpenCV CV_8U depth check (low 3 bits == 0). MaaFramework screenshots are CV_8UC3 (16).
        let depth = cv_type & 0x7;
        let elem_size = match depth {
            0 | 1 => 1usize, // CV_8U / CV_8S
            2 | 3 => 2usize, // CV_16U / CV_16S
            4 | 5 => 4usize, // CV_32S / CV_32F
            6 => 8usize,     // CV_64F
            _ => return None,
        };
        if elem_size != 1 {
            return None;
        }

        let byte_len = (w as usize)
            .checked_mul(h as usize)?
            .checked_mul(ch as usize)?;
        let slice = unsafe { std::slice::from_raw_parts(raw_ptr as *const u8, byte_len) };
        Some(visitor(slice, w as u32, h as u32, ch as u32, cv_type))
    }
}

struct StringBufGuard<'a> {
    api: &'a MaaFwApi,
    ptr: *mut c_void,
}

impl<'a> StringBufGuard<'a> {
    fn new(api: &'a MaaFwApi) -> Option<Self> {
        let ptr = unsafe { (api.str_create)() };
        if ptr.is_null() {
            None
        } else {
            Some(Self { api, ptr })
        }
    }
}

impl Drop for StringBufGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.str_destroy)(self.ptr) };
    }
}

struct ImageBufGuard<'a> {
    api: &'a MaaFwApi,
    ptr: *mut c_void,
}

impl<'a> ImageBufGuard<'a> {
    fn new(api: &'a MaaFwApi) -> Option<Self> {
        let ptr = unsafe { (api.img_create)() };
        if ptr.is_null() {
            None
        } else {
            Some(Self { api, ptr })
        }
    }
}

impl Drop for ImageBufGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.img_destroy)(self.ptr) };
    }
}

struct RectGuard<'a> {
    api: &'a MaaFwApi,
    ptr: *mut c_void,
}

impl<'a> RectGuard<'a> {
    fn new(api: &'a MaaFwApi) -> Option<Self> {
        let ptr = unsafe { (api.rect_create)() };
        if ptr.is_null() {
            None
        } else {
            Some(Self { api, ptr })
        }
    }
}

impl Drop for RectGuard<'_> {
    fn drop(&mut self) {
        unsafe { (self.api.rect_destroy)(self.ptr) };
    }
}

/// # Safety
/// `ptr` must either be null or point to a valid NUL-terminated C string.
pub unsafe fn cstr_to_string(ptr: *const c_char) -> String {
    if ptr.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(ptr) }.to_string_lossy().into_owned()
}
