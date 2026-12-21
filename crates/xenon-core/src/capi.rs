use crate::api;
use crate::engine::{Engine, EngineOptions};
use std::ffi::{CStr, CString, c_char};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Mutex;

pub const API_MAJOR: u32 = 1;
pub const API_MINOR: u32 = 0;

pub const XENON_OK: i32 = 0;
pub const XENON_E_INVALID_ARG: i32 = -1;
pub const XENON_E_CREATE_FAILED: i32 = -2;
pub const XENON_E_PANIC: i32 = -3;

pub struct XenonEngine {
    engine: Mutex<Engine>,
}

fn guard(body: impl FnOnce() -> i32) -> i32 {
    catch_unwind(AssertUnwindSafe(body)).unwrap_or(XENON_E_PANIC)
}

fn into_c(text: String) -> *mut c_char {
    CString::new(text.replace('\0', ""))
        .map(CString::into_raw)
        .unwrap_or(std::ptr::null_mut())
}

unsafe fn optional_str<'a>(ptr: *const c_char) -> Result<Option<&'a str>, ()> {
    if ptr.is_null() {
        return Ok(None);
    }
    unsafe { CStr::from_ptr(ptr) }
        .to_str()
        .map(Some)
        .map_err(|_| ())
}

#[unsafe(no_mangle)]
pub extern "C" fn xenon_api_version() -> u32 {
    (API_MAJOR << 16) | API_MINOR
}

/// # Safety
/// Pointers must be valid and strings NUL-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xenon_create(
    options_json: *const c_char,
    out_engine: *mut *mut XenonEngine,
    out_error: *mut *mut c_char,
) -> i32 {
    let report = |message: String| {
        if !out_error.is_null() {
            unsafe { *out_error = into_c(message) };
        }
    };
    guard(|| {
        if out_engine.is_null() {
            return XENON_E_INVALID_ARG;
        }
        let Ok(options) = (unsafe { optional_str(options_json) }) else {
            report("options are not valid UTF-8".into());
            return XENON_E_INVALID_ARG;
        };
        let created = EngineOptions::from_json(options).and_then(Engine::new);
        match created {
            Ok(engine) => {
                let handle = Box::new(XenonEngine {
                    engine: Mutex::new(engine),
                });
                unsafe { *out_engine = Box::into_raw(handle) };
                XENON_OK
            }
            Err(message) => {
                report(message);
                XENON_E_CREATE_FAILED
            }
        }
    })
}

/// # Safety
/// Pointers must be valid and strings NUL-terminated UTF-8.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xenon_call(
    engine: *mut XenonEngine,
    request_json: *const c_char,
    out_response: *mut *mut c_char,
) -> i32 {
    guard(|| {
        let Some(engine) = (unsafe { engine.as_ref() }) else {
            return XENON_E_INVALID_ARG;
        };
        if out_response.is_null() {
            return XENON_E_INVALID_ARG;
        }
        let Ok(Some(request)) = (unsafe { optional_str(request_json) }) else {
            return XENON_E_INVALID_ARG;
        };
        let mut engine = engine
            .engine
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let response = api::handle(&mut engine, request);
        unsafe { *out_response = into_c(response.to_string()) };
        XENON_OK
    })
}

/// # Safety
/// `text` must come from this library and be freed once.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xenon_free_string(text: *mut c_char) {
    if !text.is_null() {
        drop(unsafe { CString::from_raw(text) });
    }
}

/// # Safety
/// `engine` must come from `xenon_create` and not be used afterwards.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn xenon_destroy(engine: *mut XenonEngine) {
    if !engine.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(engine) })));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    unsafe fn take(text: *mut c_char) -> String {
        let value = unsafe { CStr::from_ptr(text) }
            .to_str()
            .unwrap()
            .to_string();
        unsafe { xenon_free_string(text) };
        value
    }

    #[test]
    fn c_api_round_trip() {
        assert_eq!(xenon_api_version() >> 16, API_MAJOR);
        let mut engine = std::ptr::null_mut();
        let mut error = std::ptr::null_mut();
        unsafe {
            let bad = CString::new(r#"{"nope":1}"#).unwrap();
            assert_eq!(
                xenon_create(bad.as_ptr(), &mut engine, &mut error),
                XENON_E_CREATE_FAILED
            );
            assert!(take(error).contains("nope"));

            assert_eq!(
                xenon_create(std::ptr::null(), &mut engine, std::ptr::null_mut()),
                XENON_OK
            );
            let request = CString::new(r#"{"cmd":"info"}"#).unwrap();
            let mut response = std::ptr::null_mut();
            assert_eq!(
                xenon_call(engine, request.as_ptr(), &mut response),
                XENON_OK
            );
            let value: serde_json::Value = serde_json::from_str(&take(response)).unwrap();
            assert_eq!(value["info"]["state"], "idle");
            assert_eq!(
                xenon_call(engine, std::ptr::null(), &mut response),
                XENON_E_INVALID_ARG
            );
            xenon_destroy(engine);
            xenon_free_string(std::ptr::null_mut());
        }
    }
}
