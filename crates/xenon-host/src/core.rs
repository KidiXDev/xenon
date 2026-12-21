use libloading::{Library, Symbol};
use serde_json::{Value, json};
use std::ffi::{CStr, CString, c_char};
use std::path::PathBuf;

const API_MAJOR: u32 = 1;

#[cfg(windows)]
const FILE_NAME: &str = "libxe54.dll";
#[cfg(target_os = "macos")]
const FILE_NAME: &str = "liblibxe54.dylib";
#[cfg(all(unix, not(target_os = "macos")))]
const FILE_NAME: &str = "liblibxe54.so";

#[repr(C)]
pub struct RawEngine {
    _private: [u8; 0],
}

type ApiVersion = unsafe extern "C" fn() -> u32;
type Create = unsafe extern "C" fn(*const c_char, *mut *mut RawEngine, *mut *mut c_char) -> i32;
type Call = unsafe extern "C" fn(*mut RawEngine, *const c_char, *mut *mut c_char) -> i32;
type FreeString = unsafe extern "C" fn(*mut c_char);
type Destroy = unsafe extern "C" fn(*mut RawEngine);

pub struct Core {
    create: Create,
    call: Call,
    free_string: FreeString,
    destroy: Destroy,
    // Keeps the function pointers above valid.
    _library: Library,
}

pub fn harden_dll_search() {
    #[cfg(windows)]
    unsafe {
        use windows::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, SetDefaultDllDirectories, SetDllDirectoryW,
        };
        let _ = SetDllDirectoryW(windows::core::w!(""));
        let _ = SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_SYSTEM32);
    }
}

fn core_path() -> Result<PathBuf, String> {
    let exe = std::env::current_exe().map_err(|error| error.to_string())?;
    let dir = exe.parent().ok_or("cannot find the sidecar folder")?;
    Ok(dir.join(FILE_NAME))
}

#[cfg(windows)]
unsafe fn open(path: &std::path::Path) -> Result<Library, libloading::Error> {
    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library as WinLibrary,
    };
    unsafe {
        WinLibrary::load_with_flags(
            path,
            LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
        )
    }
    .map(Library::from)
}

#[cfg(not(windows))]
unsafe fn open(path: &std::path::Path) -> Result<Library, libloading::Error> {
    unsafe { Library::new(path) }
}

impl Core {
    pub fn load() -> Result<Self, String> {
        let path = core_path()?;
        let library = unsafe { open(&path) }
            .map_err(|error| format!("cannot load {}: {error}", path.display()))?;
        unsafe {
            let version: Symbol<ApiVersion> = library
                .get(b"xenon_api_version\0")
                .map_err(|error| error.to_string())?;
            let found = version();
            if found >> 16 != API_MAJOR {
                return Err(format!(
                    "{FILE_NAME} speaks API {}.{}, this sidecar needs {API_MAJOR}.x",
                    found >> 16,
                    found & 0xffff
                ));
            }
            let create = *library
                .get::<Create>(b"xenon_create\0")
                .map_err(|error| error.to_string())?;
            let call = *library
                .get::<Call>(b"xenon_call\0")
                .map_err(|error| error.to_string())?;
            let free_string = *library
                .get::<FreeString>(b"xenon_free_string\0")
                .map_err(|error| error.to_string())?;
            let destroy = *library
                .get::<Destroy>(b"xenon_destroy\0")
                .map_err(|error| error.to_string())?;
            Ok(Self {
                create,
                call,
                free_string,
                destroy,
                _library: library,
            })
        }
    }

    unsafe fn take_string(&self, text: *mut c_char) -> String {
        if text.is_null() {
            return String::new();
        }
        let value = unsafe { CStr::from_ptr(text) }
            .to_string_lossy()
            .into_owned();
        unsafe { (self.free_string)(text) };
        value
    }

    pub fn create(self, options_json: &str) -> Result<EngineHandle, String> {
        let options = CString::new(options_json).map_err(|error| error.to_string())?;
        let mut engine = std::ptr::null_mut();
        let mut error = std::ptr::null_mut();
        let code = unsafe { (self.create)(options.as_ptr(), &mut engine, &mut error) };
        if code != 0 || engine.is_null() {
            let message = unsafe { self.take_string(error) };
            return Err(format!("engine could not start ({code}): {message}"));
        }
        Ok(EngineHandle { core: self, engine })
    }
}

pub struct EngineHandle {
    core: Core,
    engine: *mut RawEngine,
}

// SAFETY: xenon_call is thread safe.
unsafe impl Send for EngineHandle {}
unsafe impl Sync for EngineHandle {}

impl EngineHandle {
    pub fn call(&self, request: &str) -> Value {
        let Ok(request) = CString::new(request) else {
            return json!({ "ok": false, "error": "request contains a NUL byte" });
        };
        let mut response = std::ptr::null_mut();
        let code = unsafe { (self.core.call)(self.engine, request.as_ptr(), &mut response) };
        if code != 0 {
            return json!({ "ok": false, "error": format!("engine call failed ({code})") });
        }
        let text = unsafe { self.core.take_string(response) };
        serde_json::from_str(&text)
            .unwrap_or_else(|_| json!({ "ok": false, "error": "engine sent bad JSON" }))
    }
}

impl Drop for EngineHandle {
    fn drop(&mut self) {
        unsafe { (self.core.destroy)(self.engine) };
    }
}
