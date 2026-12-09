//! Dynamic `liblilv-0` LV2 plugin scanner and real-time `AudioProcessor` host.
//!
//! Loads `liblilv-0.so.0` (Linux) or `liblilv-0.dylib` (macOS, e.g. via Homebrew `brew install lilv`)
//! at runtime via `dlopen` so builds require zero compile-time C headers or linker flags, while
//! unlocking the full LV2 guitar ecosystem (Guitarix/GxPlugins, TooB Amp, Dragonfly, LSP, Calf, etc.).

use anyhow::{anyhow, Result};
use base64::Engine as _;
use parking_lot::Mutex;
use rig_core::{ParameterDescriptor, PluginCategory, PluginDescriptor, PluginFormat};
use rig_dsp::AudioProcessor;
use std::collections::{HashMap, HashSet, VecDeque};
use std::ffi::{CStr, CString};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex as StdMutex, OnceLock};
use tracing::{debug, info, warn};

// ---- Standard LV2 URIs ----
const LV2_CORE_AUDIO_PORT: &str = "http://lv2plug.in/ns/lv2core#AudioPort";
const LV2_CORE_CONTROL_PORT: &str = "http://lv2plug.in/ns/lv2core#ControlPort";
const LV2_CORE_CV_PORT: &str = "http://lv2plug.in/ns/lv2core#CVPort";
const LV2_CORE_INPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#InputPort";
const LV2_CORE_OUTPUT_PORT: &str = "http://lv2plug.in/ns/lv2core#OutputPort";
const LV2_CORE_TOGGLED: &str = "http://lv2plug.in/ns/lv2core#toggled";
const LV2_CORE_INTEGER: &str = "http://lv2plug.in/ns/lv2core#integer";
const LV2_CORE_ENUMERATION: &str = "http://lv2plug.in/ns/lv2core#enumeration";
const LV2_CORE_SAMPLE_RATE: &str = "http://lv2plug.in/ns/lv2core#sampleRate";
const LV2_CORE_CONNECTION_OPTIONAL: &str = "http://lv2plug.in/ns/lv2core#connectionOptional";
const LV2_CORE_IS_LIVE: &str = "http://lv2plug.in/ns/lv2core#isLive";
const LV2_CORE_HARD_RT: &str = "http://lv2plug.in/ns/lv2core#hardRTCapable";
const LV2_CORE_IN_PLACE_BROKEN: &str = "http://lv2plug.in/ns/lv2core#inPlaceBroken";
const LV2_PORT_PROPS_LOGARITHMIC: &str = "http://lv2plug.in/ns/ext/port-props#logarithmic";
const LV2_PORT_PROPS_NOT_ON_GUI: &str = "http://lv2plug.in/ns/ext/port-props#notOnGUI";
const LV2_ATOM_ATOM_PORT: &str = "http://lv2plug.in/ns/ext/atom#AtomPort";
const LV2_ATOM_SEQUENCE: &str = "http://lv2plug.in/ns/ext/atom#Sequence";
const LV2_ATOM_CHUNK: &str = "http://lv2plug.in/ns/ext/atom#Chunk";
const LV2_ATOM_INT: &str = "http://lv2plug.in/ns/ext/atom#Int";
const LV2_ATOM_FLOAT: &str = "http://lv2plug.in/ns/ext/atom#Float";
const LV2_UNITS_UNIT: &str = "http://lv2plug.in/ns/extensions/units#unit";
const LV2_UNITS_SYMBOL: &str = "http://lv2plug.in/ns/extensions/units#symbol";
const LV2_URID_MAP_URI: &str = "http://lv2plug.in/ns/ext/urid#map";
const LV2_URID_UNMAP_URI: &str = "http://lv2plug.in/ns/ext/urid#unmap";
const LV2_WORKER_SCHEDULE_URI: &str = "http://lv2plug.in/ns/ext/worker#schedule";
const LV2_WORKER_INTERFACE_URI: &str = "http://lv2plug.in/ns/ext/worker#interface";
const LV2_OPTIONS_OPTIONS_URI: &str = "http://lv2plug.in/ns/ext/options#options";
const LV2_BUF_SIZE_BOUNDED: &str = "http://lv2plug.in/ns/ext/buf-size#boundedBlockLength";
const LV2_BUF_SIZE_POWER2: &str = "http://lv2plug.in/ns/ext/buf-size#powerOf2BlockLength";
const LV2_BUF_SIZE_FIXED: &str = "http://lv2plug.in/ns/ext/buf-size#fixedBlockLength";
const LV2_BUF_SIZE_MIN: &str = "http://lv2plug.in/ns/ext/buf-size#minBlockLength";
const LV2_BUF_SIZE_MAX: &str = "http://lv2plug.in/ns/ext/buf-size#maxBlockLength";
const LV2_BUF_SIZE_NOMINAL: &str = "http://lv2plug.in/ns/ext/buf-size#nominalBlockLength";
const LV2_PARAM_SAMPLE_RATE: &str = "http://lv2plug.in/ns/ext/parameters#sampleRate";
const LV2_LOG_LOG_URI: &str = "http://lv2plug.in/ns/ext/log#log";

// ---- LV2 C ABI Structs ----
#[repr(C)]
struct Lv2Feature {
    uri: *const c_char,
    data: *mut c_void,
}

#[repr(C)]
struct Lv2Descriptor {
    uri: *const c_char,
    instantiate: Option<
        unsafe extern "C" fn(
            descriptor: *const Lv2Descriptor,
            sample_rate: f64,
            bundle_path: *const c_char,
            features: *const *const Lv2Feature,
        ) -> *mut c_void,
    >,
    connect_port: Option<unsafe extern "C" fn(instance: *mut c_void, port: u32, data: *mut c_void)>,
    activate: Option<unsafe extern "C" fn(instance: *mut c_void)>,
    run: Option<unsafe extern "C" fn(instance: *mut c_void, sample_count: u32)>,
    deactivate: Option<unsafe extern "C" fn(instance: *mut c_void)>,
    cleanup: Option<unsafe extern "C" fn(instance: *mut c_void)>,
    extension_data: Option<unsafe extern "C" fn(uri: *const c_char) -> *const c_void>,
}

/// Exact public layout of `LilvInstance` (`<lilv/lilv.h>`).
#[repr(C)]
struct LilvInstanceLayout {
    lv2_descriptor: *const Lv2Descriptor,
    lv2_handle: *mut c_void,
    pimpl: *mut c_void,
}

#[repr(C)]
struct Lv2UridMap {
    handle: *mut c_void,
    map: unsafe extern "C" fn(handle: *mut c_void, uri: *const c_char) -> u32,
}

#[repr(C)]
struct Lv2UridUnmap {
    handle: *mut c_void,
    unmap: unsafe extern "C" fn(handle: *mut c_void, urid: u32) -> *const c_char,
}

type Lv2WorkerRespondFn =
    unsafe extern "C" fn(handle: *mut c_void, size: u32, data: *const c_void) -> u32;

#[repr(C)]
struct Lv2WorkerInterface {
    work: Option<
        unsafe extern "C" fn(
            instance: *mut c_void,
            respond: Lv2WorkerRespondFn,
            handle: *mut c_void,
            size: u32,
            data: *const c_void,
        ) -> u32,
    >,
    work_response:
        Option<unsafe extern "C" fn(instance: *mut c_void, size: u32, body: *const c_void) -> u32>,
    end_run: Option<unsafe extern "C" fn(instance: *mut c_void) -> u32>,
}

#[repr(C)]
struct Lv2WorkerSchedule {
    handle: *mut c_void,
    schedule_work:
        unsafe extern "C" fn(handle: *mut c_void, size: u32, data: *const c_void) -> u32,
}

#[repr(C)]
struct Lv2OptionsOption {
    context: u32,
    subject: u32,
    key: u32,
    size: u32,
    type_: u32,
    value: *const c_void,
}

#[repr(C)]
struct Lv2LogLog {
    handle: *mut c_void,
    printf: unsafe extern "C" fn(handle: *mut c_void, type_: u32, fmt: *const c_char) -> c_int,
    vprintf: unsafe extern "C" fn(
        handle: *mut c_void,
        type_: u32,
        fmt: *const c_char,
        ap: *mut c_void,
    ) -> c_int,
}

// ---- Global URID Map / Unmap ----
struct UridStore {
    by_uri: HashMap<String, u32>,
    by_id: Vec<CString>,
}

impl UridStore {
    fn new() -> Self {
        // ID 0 is reserved as invalid in LV2
        Self {
            by_uri: HashMap::new(),
            by_id: vec![CString::new("").unwrap()],
        }
    }

    fn map(&mut self, uri: &str) -> u32 {
        if let Some(&id) = self.by_uri.get(uri) {
            return id;
        }
        let id = self.by_id.len() as u32;
        if let Ok(cs) = CString::new(uri) {
            self.by_id.push(cs);
            self.by_uri.insert(uri.to_string(), id);
            id
        } else {
            0
        }
    }

    fn unmap_ptr(&self, id: u32) -> *const c_char {
        self.by_id
            .get(id as usize)
            .map(|c| c.as_ptr())
            .unwrap_or(std::ptr::null())
    }
}

static URID_STORE: OnceLock<Mutex<UridStore>> = OnceLock::new();

fn urid_map_str(uri: &str) -> u32 {
    URID_STORE
        .get_or_init(|| Mutex::new(UridStore::new()))
        .lock()
        .map(uri)
}

unsafe extern "C" fn lv2_urid_map_cb(_handle: *mut c_void, uri: *const c_char) -> u32 {
    if uri.is_null() {
        return 0;
    }
    match CStr::from_ptr(uri).to_str() {
        Ok(s) => urid_map_str(s),
        Err(_) => 0,
    }
}

unsafe extern "C" fn lv2_urid_unmap_cb(_handle: *mut c_void, urid: u32) -> *const c_char {
    URID_STORE
        .get_or_init(|| Mutex::new(UridStore::new()))
        .lock()
        .unmap_ptr(urid)
}

unsafe extern "C" fn lv2_log_printf_cb(
    _handle: *mut c_void,
    _type: u32,
    fmt: *const c_char,
) -> c_int {
    if !fmt.is_null() {
        if let Ok(s) = CStr::from_ptr(fmt).to_str() {
            debug!("LV2 log: {}", s.trim_end());
        }
    }
    0
}

unsafe extern "C" fn lv2_log_vprintf_cb(
    _handle: *mut c_void,
    _type: u32,
    fmt: *const c_char,
    _ap: *mut c_void,
) -> c_int {
    if !fmt.is_null() {
        if let Ok(s) = CStr::from_ptr(fmt).to_str() {
            debug!("LV2 log: {}", s.trim_end());
        }
    }
    0
}

// ---- Dynamic `liblilv-0` FFI Loader ----
#[allow(non_snake_case)]
struct LilvApi {
    _dl_handle: *mut c_void,
    lilv_free: unsafe extern "C" fn(*mut c_void),
    lilv_world_new: unsafe extern "C" fn() -> *mut c_void,
    lilv_world_free: unsafe extern "C" fn(*mut c_void),
    lilv_world_load_all: unsafe extern "C" fn(*mut c_void),
    lilv_world_load_bundle: unsafe extern "C" fn(*mut c_void, *const c_void),
    lilv_world_get_all_plugins: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_new_uri: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    lilv_new_file_uri:
        unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char) -> *mut c_void,
    lilv_node_free: unsafe extern "C" fn(*mut c_void),
    lilv_node_as_string: unsafe extern "C" fn(*const c_void) -> *const c_char,
    lilv_node_as_uri: unsafe extern "C" fn(*const c_void) -> *const c_char,
    lilv_node_as_float: unsafe extern "C" fn(*const c_void) -> f32,
    lilv_node_as_int: unsafe extern "C" fn(*const c_void) -> c_int,
    lilv_node_is_float: unsafe extern "C" fn(*const c_void) -> bool,
    lilv_node_is_int: unsafe extern "C" fn(*const c_void) -> bool,
    lilv_plugins_begin: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_plugins_is_end: unsafe extern "C" fn(*const c_void, *mut c_void) -> bool,
    lilv_plugins_next: unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void,
    lilv_plugins_get: unsafe extern "C" fn(*const c_void, *mut c_void) -> *const c_void,
    lilv_plugins_get_by_uri: unsafe extern "C" fn(*const c_void, *const c_void) -> *const c_void,
    lilv_plugin_get_uri: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_plugin_get_bundle_uri: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_plugin_get_name: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_plugin_get_author_name: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_plugin_get_class: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_plugin_class_get_uri: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_plugin_get_required_features: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_plugin_get_num_ports: unsafe extern "C" fn(*const c_void) -> u32,
    lilv_plugin_get_port_by_index: unsafe extern "C" fn(*const c_void, u32) -> *const c_void,
    lilv_plugin_instantiate: unsafe extern "C" fn(
        *const c_void,
        f64,
        *const *const Lv2Feature,
    ) -> *mut LilvInstanceLayout,
    lilv_nodes_begin: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_nodes_is_end: unsafe extern "C" fn(*const c_void, *mut c_void) -> bool,
    lilv_nodes_next: unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void,
    lilv_nodes_get: unsafe extern "C" fn(*const c_void, *mut c_void) -> *const c_void,
    lilv_nodes_free: unsafe extern "C" fn(*mut c_void),
    lilv_port_is_a: unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool,
    lilv_port_get_name: unsafe extern "C" fn(*const c_void, *const c_void) -> *mut c_void,
    lilv_port_get_symbol: unsafe extern "C" fn(*const c_void, *const c_void) -> *const c_void,
    lilv_port_get_range: unsafe extern "C" fn(
        *const c_void,
        *const c_void,
        *mut *mut c_void,
        *mut *mut c_void,
        *mut *mut c_void,
    ),
    lilv_port_has_property:
        unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> bool,
    lilv_port_get_value:
        unsafe extern "C" fn(*const c_void, *const c_void, *const c_void) -> *mut c_void,
    lilv_port_get_scale_points: unsafe extern "C" fn(*const c_void, *const c_void) -> *mut c_void,
    lilv_scale_points_begin: unsafe extern "C" fn(*const c_void) -> *mut c_void,
    lilv_scale_points_is_end: unsafe extern "C" fn(*const c_void, *mut c_void) -> bool,
    lilv_scale_points_next: unsafe extern "C" fn(*const c_void, *mut c_void) -> *mut c_void,
    lilv_scale_points_get: unsafe extern "C" fn(*const c_void, *mut c_void) -> *const c_void,
    lilv_scale_points_free: unsafe extern "C" fn(*mut c_void),
    lilv_scale_point_get_label: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_scale_point_get_value: unsafe extern "C" fn(*const c_void) -> *const c_void,
    lilv_instance_free: unsafe extern "C" fn(*mut LilvInstanceLayout),
    lilv_file_uri_parse: unsafe extern "C" fn(*const c_char, *mut *mut c_char) -> *mut c_char,
    lilv_world_get: unsafe extern "C" fn(
        *mut c_void,
        *const c_void,
        *const c_void,
        *const c_void,
    ) -> *mut c_void,
}

unsafe impl Send for LilvApi {}
unsafe impl Sync for LilvApi {}

impl LilvApi {
    #[cfg(unix)]
    fn load() -> Option<Self> {
        #[cfg(target_os = "macos")]
        const CANDIDATES: &[&str] = &[
            "liblilv-0.dylib",
            "/opt/homebrew/lib/liblilv-0.dylib",
            "/usr/local/lib/liblilv-0.dylib",
        ];
        #[cfg(not(target_os = "macos"))]
        const CANDIDATES: &[&str] = &["liblilv-0.so.0", "liblilv-0.so"];

        let mut handle = std::ptr::null_mut();
        for name in CANDIDATES {
            if let Ok(cs) = CString::new(*name) {
                let h = unsafe { libc::dlopen(cs.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
                if !h.is_null() {
                    info!("Loaded LV2 runtime library '{}'", name);
                    handle = h;
                    break;
                }
            }
        }
        if handle.is_null() {
            debug!("liblilv-0 not found; LV2 plugin hosting disabled on this system");
            return None;
        }

        macro_rules! sym {
            ($name:ident) => {{
                let cs = CString::new(stringify!($name)).unwrap();
                let ptr = unsafe { libc::dlsym(handle, cs.as_ptr()) };
                if ptr.is_null() {
                    warn!("liblilv-0 missing symbol {}", stringify!($name));
                    unsafe { libc::dlclose(handle) };
                    return None;
                }
                unsafe { std::mem::transmute(ptr) }
            }};
        }

        Some(Self {
            _dl_handle: handle,
            lilv_free: sym!(lilv_free),
            lilv_world_new: sym!(lilv_world_new),
            lilv_world_free: sym!(lilv_world_free),
            lilv_world_load_all: sym!(lilv_world_load_all),
            lilv_world_load_bundle: sym!(lilv_world_load_bundle),
            lilv_world_get_all_plugins: sym!(lilv_world_get_all_plugins),
            lilv_new_uri: sym!(lilv_new_uri),
            lilv_new_file_uri: sym!(lilv_new_file_uri),
            lilv_node_free: sym!(lilv_node_free),
            lilv_node_as_string: sym!(lilv_node_as_string),
            lilv_node_as_uri: sym!(lilv_node_as_uri),
            lilv_node_as_float: sym!(lilv_node_as_float),
            lilv_node_as_int: sym!(lilv_node_as_int),
            lilv_node_is_float: sym!(lilv_node_is_float),
            lilv_node_is_int: sym!(lilv_node_is_int),
            lilv_plugins_begin: sym!(lilv_plugins_begin),
            lilv_plugins_is_end: sym!(lilv_plugins_is_end),
            lilv_plugins_next: sym!(lilv_plugins_next),
            lilv_plugins_get: sym!(lilv_plugins_get),
            lilv_plugins_get_by_uri: sym!(lilv_plugins_get_by_uri),
            lilv_plugin_get_uri: sym!(lilv_plugin_get_uri),
            lilv_plugin_get_bundle_uri: sym!(lilv_plugin_get_bundle_uri),
            lilv_plugin_get_name: sym!(lilv_plugin_get_name),
            lilv_plugin_get_author_name: sym!(lilv_plugin_get_author_name),
            lilv_plugin_get_class: sym!(lilv_plugin_get_class),
            lilv_plugin_class_get_uri: sym!(lilv_plugin_class_get_uri),
            lilv_plugin_get_required_features: sym!(lilv_plugin_get_required_features),
            lilv_plugin_get_num_ports: sym!(lilv_plugin_get_num_ports),
            lilv_plugin_get_port_by_index: sym!(lilv_plugin_get_port_by_index),
            lilv_plugin_instantiate: sym!(lilv_plugin_instantiate),
            lilv_nodes_begin: sym!(lilv_nodes_begin),
            lilv_nodes_is_end: sym!(lilv_nodes_is_end),
            lilv_nodes_next: sym!(lilv_nodes_next),
            lilv_nodes_get: sym!(lilv_nodes_get),
            lilv_nodes_free: sym!(lilv_nodes_free),
            lilv_port_is_a: sym!(lilv_port_is_a),
            lilv_port_get_name: sym!(lilv_port_get_name),
            lilv_port_get_symbol: sym!(lilv_port_get_symbol),
            lilv_port_get_range: sym!(lilv_port_get_range),
            lilv_port_has_property: sym!(lilv_port_has_property),
            lilv_port_get_value: sym!(lilv_port_get_value),
            lilv_port_get_scale_points: sym!(lilv_port_get_scale_points),
            lilv_scale_points_begin: sym!(lilv_scale_points_begin),
            lilv_scale_points_is_end: sym!(lilv_scale_points_is_end),
            lilv_scale_points_next: sym!(lilv_scale_points_next),
            lilv_scale_points_get: sym!(lilv_scale_points_get),
            lilv_scale_points_free: sym!(lilv_scale_points_free),
            lilv_scale_point_get_label: sym!(lilv_scale_point_get_label),
            lilv_scale_point_get_value: sym!(lilv_scale_point_get_value),
            lilv_instance_free: sym!(lilv_instance_free),
            lilv_file_uri_parse: sym!(lilv_file_uri_parse),
            lilv_world_get: sym!(lilv_world_get),
        })
    }

    #[cfg(not(unix))]
    fn load() -> Option<Self> {
        None
    }
}

struct Lv2Nodes {
    audio_port: *mut c_void,
    control_port: *mut c_void,
    cv_port: *mut c_void,
    atom_port: *mut c_void,
    input_port: *mut c_void,
    output_port: *mut c_void,
    toggled: *mut c_void,
    integer: *mut c_void,
    enumeration: *mut c_void,
    sample_rate: *mut c_void,
    logarithmic: *mut c_void,
    not_on_gui: *mut c_void,
    connection_optional: *mut c_void,
    units_unit: *mut c_void,
    units_symbol: *mut c_void,
}

struct LilvRuntime {
    api: &'static LilvApi,
    world: *mut c_void,
    nodes: Lv2Nodes,
}

unsafe impl Send for LilvRuntime {}

impl LilvRuntime {
    fn new(api: &'static LilvApi) -> Self {
        unsafe {
            let world = (api.lilv_world_new)();
            (api.lilv_world_load_all)(world);
            Self::load_local_bundles(api, world);
            let uri = |s: &str| {
                let cs = CString::new(s).unwrap();
                (api.lilv_new_uri)(world, cs.as_ptr())
            };
            let nodes = Lv2Nodes {
                audio_port: uri(LV2_CORE_AUDIO_PORT),
                control_port: uri(LV2_CORE_CONTROL_PORT),
                cv_port: uri(LV2_CORE_CV_PORT),
                atom_port: uri(LV2_ATOM_ATOM_PORT),
                input_port: uri(LV2_CORE_INPUT_PORT),
                output_port: uri(LV2_CORE_OUTPUT_PORT),
                toggled: uri(LV2_CORE_TOGGLED),
                integer: uri(LV2_CORE_INTEGER),
                enumeration: uri(LV2_CORE_ENUMERATION),
                sample_rate: uri(LV2_CORE_SAMPLE_RATE),
                logarithmic: uri(LV2_PORT_PROPS_LOGARITHMIC),
                not_on_gui: uri(LV2_PORT_PROPS_NOT_ON_GUI),
                connection_optional: uri(LV2_CORE_CONNECTION_OPTIONAL),
                units_unit: uri(LV2_UNITS_UNIT),
                units_symbol: uri(LV2_UNITS_SYMBOL),
            };
            Self { api, world, nodes }
        }
    }

    unsafe fn load_local_bundles(api: &LilvApi, world: *mut c_void) {
        let local_lv2 = rig_core::Storage::default_root().join("plugins").join("lv2");
        if !local_lv2.is_dir() {
            return;
        }
        if let Ok(entries) = std::fs::read_dir(&local_lv2) {
            for entry in entries.flatten() {
                let p = entry.path();
                if p.is_dir()
                    && p.extension()
                        .and_then(|e| e.to_str())
                        .map(|e| e.eq_ignore_ascii_case("lv2"))
                        .unwrap_or(false)
                {
                    let mut s = p.to_string_lossy().to_string();
                    if !s.ends_with('/') {
                        s.push('/');
                    }
                    if let Ok(cs) = CString::new(s) {
                        let uri_node = (api.lilv_new_file_uri)(world, std::ptr::null(), cs.as_ptr());
                        if !uri_node.is_null() {
                            (api.lilv_world_load_bundle)(world, uri_node);
                            (api.lilv_node_free)(uri_node);
                        }
                    }
                }
            }
        }
    }

    fn reload(&mut self) {
        unsafe {
            let api = self.api;
            for n in [
                self.nodes.audio_port,
                self.nodes.control_port,
                self.nodes.cv_port,
                self.nodes.atom_port,
                self.nodes.input_port,
                self.nodes.output_port,
                self.nodes.toggled,
                self.nodes.integer,
                self.nodes.enumeration,
                self.nodes.sample_rate,
                self.nodes.logarithmic,
                self.nodes.not_on_gui,
                self.nodes.connection_optional,
                self.nodes.units_unit,
                self.nodes.units_symbol,
            ] {
                if !n.is_null() {
                    (api.lilv_node_free)(n);
                }
            }
            (api.lilv_world_free)(self.world);
        }
        *self = Self::new(self.api);
    }
}

static LILV_API: OnceLock<Option<LilvApi>> = OnceLock::new();
static LILV_RUNTIME: OnceLock<Mutex<LilvRuntime>> = OnceLock::new();

fn lilv_api() -> Option<&'static LilvApi> {
    LILV_API.get_or_init(LilvApi::load).as_ref()
}

fn lilv_runtime() -> Option<&'static Mutex<LilvRuntime>> {
    let api = lilv_api()?;
    Some(LILV_RUNTIME.get_or_init(|| Mutex::new(LilvRuntime::new(api))))
}

pub fn is_available() -> bool {
    lilv_api().is_some()
}

unsafe fn node_to_string(api: &LilvApi, node: *const c_void) -> Option<String> {
    if node.is_null() {
        return None;
    }
    let ptr = (api.lilv_node_as_string)(node);
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_string())
}

unsafe fn node_to_uri(api: &LilvApi, node: *const c_void) -> Option<String> {
    if node.is_null() {
        return None;
    }
    let ptr = (api.lilv_node_as_uri)(node);
    if ptr.is_null() {
        return None;
    }
    CStr::from_ptr(ptr).to_str().ok().map(|s| s.to_string())
}

unsafe fn node_to_f32(api: &LilvApi, node: *const c_void) -> Option<f32> {
    if node.is_null() {
        return None;
    }
    if (api.lilv_node_is_float)(node) {
        Some((api.lilv_node_as_float)(node))
    } else if (api.lilv_node_is_int)(node) {
        Some((api.lilv_node_as_int)(node) as f32)
    } else {
        None
    }
}

fn is_supported_required_feature(uri: &str) -> bool {
    matches!(
        uri,
        LV2_URID_MAP_URI
            | LV2_URID_UNMAP_URI
            | LV2_WORKER_SCHEDULE_URI
            | LV2_OPTIONS_OPTIONS_URI
            | LV2_BUF_SIZE_BOUNDED
            | LV2_BUF_SIZE_POWER2
            | LV2_BUF_SIZE_FIXED
            | LV2_LOG_LOG_URI
            | LV2_CORE_HARD_RT
            | LV2_CORE_IS_LIVE
            | LV2_CORE_IN_PLACE_BROKEN
    )
}

fn category_from_lv2_class(class_uri: &str, name: &str, author: &str) -> PluginCategory {
    let tail = class_uri.rsplit('#').next().unwrap_or(class_uri);
    match tail {
        "DistortionPlugin" | "WaveshaperPlugin" => PluginCategory::Distortion,
        "AmplifierPlugin" | "SimulatorPlugin" => PluginCategory::Amp,
        "ReverbPlugin" => PluginCategory::Reverb,
        "DelayPlugin" => PluginCategory::Delay,
        "ChorusPlugin" | "FlangerPlugin" | "PhaserPlugin" | "ModulatorPlugin" => {
            PluginCategory::Modulation
        }
        "CompressorPlugin" | "DynamicsPlugin" | "ExpanderPlugin" | "GatePlugin"
        | "LimiterPlugin" => PluginCategory::Dynamics,
        "EQPlugin" | "FilterPlugin" | "BandpassPlugin" | "HighpassPlugin" | "LowpassPlugin"
        | "MultiEQPlugin" | "ParaEQPlugin" | "AllpassPlugin" | "CombPlugin" => PluginCategory::Eq,
        "PitchPlugin" => PluginCategory::Pitch,
        "UtilityPlugin" | "MixerPlugin" | "ConverterPlugin" | "AnalyserPlugin"
        | "SpatialPlugin" => PluginCategory::Utility,
        _ => PluginCategory::infer(name, author),
    }
}

/// Scans all installed system LV2 bundles plus `<data_dir>/plugins/lv2`.
pub fn scan_lv2_plugins() -> Vec<PluginDescriptor> {
    let Some(rt_mutex) = lilv_runtime() else {
        return Vec::new();
    };
    let mut rt = rt_mutex.lock();
    rt.reload();

    let api = rt.api;
    let mut out = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    unsafe {
        let plugins = (api.lilv_world_get_all_plugins)(rt.world);
        if plugins.is_null() {
            return out;
        }
        let mut iter = (api.lilv_plugins_begin)(plugins);
        while !(api.lilv_plugins_is_end)(plugins, iter) {
            let plugin = (api.lilv_plugins_get)(plugins, iter);
            iter = (api.lilv_plugins_next)(plugins, iter);
            if plugin.is_null() {
                continue;
            }

            let Some(uri) = node_to_uri(api, (api.lilv_plugin_get_uri)(plugin)) else {
                continue;
            };
            // Skip meta-host plugins (like Carla rack-inside-LV2) and duplicates
            if uri.contains("kxstudio.sf.net/ns/carla") {
                continue;
            }
            let uid = format!("lv2:{}", uri);
            if !seen.insert(uid.clone()) {
                continue;
            }

            // Skip plugins requiring host features we don't support (e.g. pipedal#host)
            let req_nodes = (api.lilv_plugin_get_required_features)(plugin);
            let mut unsupported_req = false;
            if !req_nodes.is_null() {
                let mut r_it = (api.lilv_nodes_begin)(req_nodes);
                while !(api.lilv_nodes_is_end)(req_nodes, r_it) {
                    let n = (api.lilv_nodes_get)(req_nodes, r_it);
                    r_it = (api.lilv_nodes_next)(req_nodes, r_it);
                    if let Some(f_uri) = node_to_uri(api, n) {
                        if !is_supported_required_feature(&f_uri) {
                            unsupported_req = true;
                            break;
                        }
                    }
                }
                (api.lilv_nodes_free)(req_nodes);
            }
            if unsupported_req {
                continue;
            }

            // Must have audio ports (at least 1 audio input and 1 audio output for guitar rig blocks)
            let num_ports = (api.lilv_plugin_get_num_ports)(plugin);
            let mut audio_in = 0usize;
            let mut audio_out = 0usize;
            for p_idx in 0..num_ports {
                let port = (api.lilv_plugin_get_port_by_index)(plugin, p_idx);
                if port.is_null() {
                    continue;
                }
                if (api.lilv_port_is_a)(plugin, port, rt.nodes.audio_port) {
                    if (api.lilv_port_is_a)(plugin, port, rt.nodes.input_port) {
                        audio_in += 1;
                    } else if (api.lilv_port_is_a)(plugin, port, rt.nodes.output_port) {
                        audio_out += 1;
                    }
                }
            }
            if audio_in == 0 || audio_out == 0 {
                continue;
            }

            let name_node = (api.lilv_plugin_get_name)(plugin);
            let name = node_to_string(api, name_node).unwrap_or_else(|| uri.clone());
            if !name_node.is_null() {
                (api.lilv_node_free)(name_node);
            }

            let author_node = (api.lilv_plugin_get_author_name)(plugin);
            let manufacturer = node_to_string(api, author_node)
                .filter(|s| !s.trim().is_empty())
                .unwrap_or_else(|| "LV2".into());
            if !author_node.is_null() {
                (api.lilv_node_free)(author_node);
            }

            let class_ptr = (api.lilv_plugin_get_class)(plugin);
            let class_uri = if !class_ptr.is_null() {
                node_to_uri(api, (api.lilv_plugin_class_get_uri)(class_ptr)).unwrap_or_default()
            } else {
                String::new()
            };
            let is_instrument = class_uri.ends_with("InstrumentPlugin");
            if is_instrument {
                continue;
            }

            let bundle_uri_str =
                node_to_uri(api, (api.lilv_plugin_get_bundle_uri)(plugin)).unwrap_or_default();
            let path = if !bundle_uri_str.is_empty() {
                if let Ok(cs) = CString::new(bundle_uri_str.as_str()) {
                    let parsed = (api.lilv_file_uri_parse)(cs.as_ptr(), std::ptr::null_mut());
                    if !parsed.is_null() {
                        let s = CStr::from_ptr(parsed).to_string_lossy().to_string();
                        (api.lilv_free)(parsed as *mut c_void);
                        s
                    } else {
                        bundle_uri_str
                    }
                } else {
                    bundle_uri_str
                }
            } else {
                String::new()
            };

            let category = category_from_lv2_class(&class_uri, &name, &manufacturer);

            out.push(PluginDescriptor {
                uid,
                name,
                manufacturer,
                format: PluginFormat::Lv2,
                category,
                path,
                version: "LV2".into(),
                is_instrument: false,
                has_gui: false,
                favorite: false,
            });
        }
    }

    info!("Scanned {} compatible LV2 audio effect plugins", out.len());
    out
}

// ---- LV2 Worker Queue ----
struct WorkerShared {
    pending_jobs: StdMutex<(VecDeque<Vec<u8>>, bool)>, // (jobs, shutdown)
    cv: Condvar,
    responses: Mutex<VecDeque<Vec<u8>>>,
}

impl WorkerShared {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pending_jobs: StdMutex::new((VecDeque::new(), false)),
            cv: Condvar::new(),
            responses: Mutex::new(VecDeque::new()),
        })
    }
}

unsafe extern "C" fn lv2_schedule_work_cb(
    handle: *mut c_void,
    size: u32,
    data: *const c_void,
) -> u32 {
    if handle.is_null() {
        return 1;
    }
    let shared = &*(handle as *const WorkerShared);
    let payload = if size > 0 && !data.is_null() {
        std::slice::from_raw_parts(data as *const u8, size as usize).to_vec()
    } else {
        Vec::new()
    };
    if let Ok(mut guard) = shared.pending_jobs.lock() {
        guard.0.push_back(payload);
        shared.cv.notify_one();
        0
    } else {
        1
    }
}

unsafe extern "C" fn lv2_worker_respond_cb(
    handle: *mut c_void,
    size: u32,
    data: *const c_void,
) -> u32 {
    if handle.is_null() {
        return 1;
    }
    let shared = &*(handle as *const WorkerShared);
    let payload = if size > 0 && !data.is_null() {
        std::slice::from_raw_parts(data as *const u8, size as usize).to_vec()
    } else {
        Vec::new()
    };
    shared.responses.lock().push_back(payload);
    0
}

// ---- Pinned Host Features (live for entire plugin instance lifetime) ----
#[allow(dead_code)]
struct Lv2HostFeatures {
    uri_urid_map: CString,
    uri_urid_unmap: CString,
    uri_worker_schedule: CString,
    uri_options: CString,
    uri_bounded: CString,
    uri_log: CString,
    urid_map: Box<Lv2UridMap>,
    urid_unmap: Box<Lv2UridUnmap>,
    worker_schedule: Box<Lv2WorkerSchedule>,
    log_log: Box<Lv2LogLog>,
    opt_min_block: Box<i32>,
    opt_max_block: Box<i32>,
    opt_nom_block: Box<i32>,
    opt_sample_rate: Box<f32>,
    options: Box<[Lv2OptionsOption]>,
    features: Box<[Lv2Feature]>,
    feature_ptrs: Vec<*const Lv2Feature>,
    worker_shared: Arc<WorkerShared>,
}

impl Lv2HostFeatures {
    fn new(sample_rate: f64, max_block_size: usize) -> Box<Self> {
        let worker_shared = WorkerShared::new();
        let worker_ptr = Arc::as_ptr(&worker_shared) as *mut c_void;

        let uri_urid_map = CString::new(LV2_URID_MAP_URI).unwrap();
        let uri_urid_unmap = CString::new(LV2_URID_UNMAP_URI).unwrap();
        let uri_worker_schedule = CString::new(LV2_WORKER_SCHEDULE_URI).unwrap();
        let uri_options = CString::new(LV2_OPTIONS_OPTIONS_URI).unwrap();
        let uri_bounded = CString::new(LV2_BUF_SIZE_BOUNDED).unwrap();
        let uri_log = CString::new(LV2_LOG_LOG_URI).unwrap();

        let mut urid_map = Box::new(Lv2UridMap {
            handle: std::ptr::null_mut(),
            map: lv2_urid_map_cb,
        });
        let mut urid_unmap = Box::new(Lv2UridUnmap {
            handle: std::ptr::null_mut(),
            unmap: lv2_urid_unmap_cb,
        });
        let mut worker_schedule = Box::new(Lv2WorkerSchedule {
            handle: worker_ptr,
            schedule_work: lv2_schedule_work_cb,
        });
        let mut log_log = Box::new(Lv2LogLog {
            handle: std::ptr::null_mut(),
            printf: lv2_log_printf_cb,
            vprintf: lv2_log_vprintf_cb,
        });

        let opt_min_block = Box::new(1i32);
        let opt_max_block = Box::new(max_block_size as i32);
        let opt_nom_block = Box::new(max_block_size.min(128) as i32);
        let opt_sample_rate = Box::new(sample_rate as f32);

        let urid_int = urid_map_str(LV2_ATOM_INT);
        let urid_float = urid_map_str(LV2_ATOM_FLOAT);
        let mut options = vec![
            Lv2OptionsOption {
                context: 0, // LV2_OPTIONS_INSTANCE
                subject: 0,
                key: urid_map_str(LV2_BUF_SIZE_MIN),
                size: std::mem::size_of::<i32>() as u32,
                type_: urid_int,
                value: &*opt_min_block as *const i32 as *const c_void,
            },
            Lv2OptionsOption {
                context: 0,
                subject: 0,
                key: urid_map_str(LV2_BUF_SIZE_MAX),
                size: std::mem::size_of::<i32>() as u32,
                type_: urid_int,
                value: &*opt_max_block as *const i32 as *const c_void,
            },
            Lv2OptionsOption {
                context: 0,
                subject: 0,
                key: urid_map_str(LV2_BUF_SIZE_NOMINAL),
                size: std::mem::size_of::<i32>() as u32,
                type_: urid_int,
                value: &*opt_nom_block as *const i32 as *const c_void,
            },
            Lv2OptionsOption {
                context: 0,
                subject: 0,
                key: urid_map_str(LV2_PARAM_SAMPLE_RATE),
                size: std::mem::size_of::<f32>() as u32,
                type_: urid_float,
                value: &*opt_sample_rate as *const f32 as *const c_void,
            },
            // Sentinel null terminator
            Lv2OptionsOption {
                context: 0,
                subject: 0,
                key: 0,
                size: 0,
                type_: 0,
                value: std::ptr::null(),
            },
        ]
        .into_boxed_slice();

        let features = vec![
            Lv2Feature {
                uri: uri_urid_map.as_ptr(),
                data: &mut *urid_map as *mut Lv2UridMap as *mut c_void,
            },
            Lv2Feature {
                uri: uri_urid_unmap.as_ptr(),
                data: &mut *urid_unmap as *mut Lv2UridUnmap as *mut c_void,
            },
            Lv2Feature {
                uri: uri_worker_schedule.as_ptr(),
                data: &mut *worker_schedule as *mut Lv2WorkerSchedule as *mut c_void,
            },
            Lv2Feature {
                uri: uri_options.as_ptr(),
                data: options.as_mut_ptr() as *mut c_void,
            },
            Lv2Feature {
                uri: uri_bounded.as_ptr(),
                data: std::ptr::null_mut(),
            },
            Lv2Feature {
                uri: uri_log.as_ptr(),
                data: &mut *log_log as *mut Lv2LogLog as *mut c_void,
            },
        ]
        .into_boxed_slice();

        let mut feature_ptrs: Vec<*const Lv2Feature> =
            features.iter().map(|f| f as *const Lv2Feature).collect();
        feature_ptrs.push(std::ptr::null());

        Box::new(Self {
            uri_urid_map,
            uri_urid_unmap,
            uri_worker_schedule,
            uri_options,
            uri_bounded,
            uri_log,
            urid_map,
            urid_unmap,
            worker_schedule,
            log_log,
            opt_min_block,
            opt_max_block,
            opt_nom_block,
            opt_sample_rate,
            options,
            features,
            feature_ptrs,
            worker_shared,
        })
    }
}

// ---- Control Port Metadata ----
struct Lv2ControlParam {
    port_index: u32,
    symbol: String,
    name: String,
    min: f32,
    max: f32,
    default_val: f32,
    unit: String,
    is_toggle: bool,
    is_integer: bool,
    is_logarithmic: bool,
    kind: String,
    scale_points: Vec<(f32, String)>,
}

impl Lv2ControlParam {
    fn raw_to_norm(&self, raw: f32) -> f32 {
        if self.is_toggle {
            return if raw >= 0.5 { 1.0 } else { 0.0 };
        }
        let span = self.max - self.min;
        if span.abs() < 1e-12 {
            return 0.0;
        }
        let clamped = raw.clamp(self.min, self.max);
        if self.is_logarithmic && self.min > 0.0 && self.max > self.min {
            ((clamped / self.min).ln() / (self.max / self.min).ln()).clamp(0.0, 1.0)
        } else {
            ((clamped - self.min) / span).clamp(0.0, 1.0)
        }
    }

    fn norm_to_raw(&self, norm: f32) -> f32 {
        let n = norm.clamp(0.0, 1.0);
        if self.is_toggle {
            return if n >= 0.5 { 1.0 } else { 0.0 };
        }
        let raw = if self.is_logarithmic && self.min > 0.0 && self.max > self.min {
            self.min * (self.max / self.min).powf(n)
        } else {
            self.min + (self.max - self.min) * n
        };
        if self.is_integer || self.kind == "choice" {
            if !self.scale_points.is_empty() && self.kind == "choice" {
                // Snap to nearest scale point value
                let mut best = self.scale_points[0].0;
                let mut best_d = (raw - best).abs();
                for &(v, _) in &self.scale_points {
                    let d = (raw - v).abs();
                    if d < best_d {
                        best_d = d;
                        best = v;
                    }
                }
                best
            } else {
                raw.round().clamp(self.min, self.max)
            }
        } else {
            raw.clamp(self.min, self.max)
        }
    }

    fn format_raw(&self, raw: f32) -> String {
        if self.is_toggle {
            return if raw >= 0.5 { "On".into() } else { "Off".into() };
        }
        if !self.scale_points.is_empty() {
            for (v, lbl) in &self.scale_points {
                if (raw - *v).abs() < 1e-3 {
                    return lbl.clone();
                }
            }
        }
        let num = if self.is_integer {
            format!("{}", raw.round() as i64)
        } else if (self.max - self.min).abs() >= 50.0 {
            format!("{:.0}", raw)
        } else if (self.max - self.min).abs() >= 10.0 {
            format!("{:.1}", raw)
        } else {
            format!("{:.2}", raw)
        };
        if self.unit.is_empty() {
            num
        } else {
            format!("{} {}", num, self.unit)
        }
    }

    fn to_descriptor(&self, index: usize, current_raw: f32) -> ParameterDescriptor {
        let mut value_strings = Vec::new();
        let mut value_norms = Vec::new();
        if self.is_toggle {
            value_strings = vec!["Off".into(), "On".into()];
            value_norms = vec![0.0, 1.0];
        } else if self.kind == "choice" && self.scale_points.len() >= 2 {
            for (v, lbl) in &self.scale_points {
                value_strings.push(lbl.clone());
                value_norms.push(self.raw_to_norm(*v));
            }
        }
        ParameterDescriptor {
            index,
            name: self.name.clone(),
            min: self.min,
            max: self.max,
            default_value: self.raw_to_norm(self.default_val),
            value: self.raw_to_norm(current_raw),
            unit: self.unit.clone(),
            is_toggle: self.is_toggle,
            kind: self.kind.clone(),
            value_strings,
            value_norms,
            display_value: Some(self.format_raw(current_raw)),
        }
    }
}

/// Real-time LV2 audio plugin instance implementing `rig_dsp::AudioProcessor`.
pub struct Lv2Processor {
    instance: *mut LilvInstanceLayout,
    audio_in_ports: Vec<u32>,
    audio_out_ports: Vec<u32>,
    ctrl_params: Vec<Lv2ControlParam>,
    ctrl_in_vals: Box<[f32]>,
    _ctrl_out_vals: Box<[f32]>,
    // Aligned 8-byte Atom sequence buffers (stored as Vec<u64>)
    _atom_in_bufs: Vec<Box<[u64]>>,
    atom_out_bufs: Vec<(u32, Box<[u64]>)>,
    _cv_bufs: Vec<Box<[f32]>>,
    // Audio scratch buffers (ensures boundedBlockLength and protects against inPlaceBroken)
    max_block: usize,
    in_l_buf: Box<[f32]>,
    in_r_buf: Box<[f32]>,
    out_l_buf: Box<[f32]>,
    out_r_buf: Box<[f32]>,
    _zero_buf: Box<[f32]>,
    _sink_buf: Box<[f32]>,
    atom_chunk_urid: u32,
    worker_iface: Option<*const Lv2WorkerInterface>,
    worker_thread: Option<std::thread::JoinHandle<()>>,
    worker_alive: Arc<AtomicBool>,
    // MUST remain last (dropped strictly after `lilv_instance_free`)!
    features: Box<Lv2HostFeatures>,
}

unsafe impl Send for Lv2Processor {}

impl Lv2Processor {
    pub fn load(uri: &str, sample_rate: f64, max_block_size: usize) -> Result<Self> {
        let rt_mutex = lilv_runtime().ok_or_else(|| {
            anyhow!(
                "LV2 runtime library (liblilv-0) not found on this machine. On Linux install liblilv-0-0; on macOS run: brew install lilv"
            )
        })?;
        let rt = rt_mutex.lock();
        let api = rt.api;
        let max_block = max_block_size.max(512).min(8192);

        let uri_cs = CString::new(uri).map_err(|_| anyhow!("Invalid LV2 URI '{}'", uri))?;
        let plugin = unsafe {
            let uri_node = (api.lilv_new_uri)(rt.world, uri_cs.as_ptr());
            if uri_node.is_null() {
                return Err(anyhow!("Invalid LV2 URI '{}'", uri));
            }
            let plugins = (api.lilv_world_get_all_plugins)(rt.world);
            let p = (api.lilv_plugins_get_by_uri)(plugins, uri_node);
            (api.lilv_node_free)(uri_node);
            if p.is_null() {
                return Err(anyhow!("LV2 plugin '{}' not found. Try rescanning plugins.", uri));
            }
            p
        };

        let features = Lv2HostFeatures::new(sample_rate, max_block);

        let instance = unsafe {
            (api.lilv_plugin_instantiate)(plugin, sample_rate, features.feature_ptrs.as_ptr())
        };
        if instance.is_null() {
            return Err(anyhow!("Failed to instantiate LV2 plugin '{}'", uri));
        }

        // Inspect all ports
        let num_ports = unsafe { (api.lilv_plugin_get_num_ports)(plugin) };
        let mut audio_in_ports = Vec::new();
        let mut audio_out_ports = Vec::new();
        let mut ctrl_params = Vec::new();
        let mut ctrl_in_vals_vec = Vec::new();
        let mut ctrl_out_ports = Vec::new();
        let mut atom_in_ports = Vec::new();
        let mut atom_out_ports = Vec::new();
        let mut cv_ports = Vec::new();

        unsafe {
            for p_idx in 0..num_ports {
                let port = (api.lilv_plugin_get_port_by_index)(plugin, p_idx);
                if port.is_null() {
                    continue;
                }
                let is_in = (api.lilv_port_is_a)(plugin, port, rt.nodes.input_port);
                let is_out = (api.lilv_port_is_a)(plugin, port, rt.nodes.output_port);

                if (api.lilv_port_is_a)(plugin, port, rt.nodes.audio_port) {
                    if is_in {
                        audio_in_ports.push(p_idx);
                    } else if is_out {
                        audio_out_ports.push(p_idx);
                    }
                } else if (api.lilv_port_is_a)(plugin, port, rt.nodes.control_port) {
                    if is_in {
                        let name_node = (api.lilv_port_get_name)(plugin, port);
                        let p_name = node_to_string(api, name_node)
                            .unwrap_or_else(|| format!("Param {}", p_idx));
                        if !name_node.is_null() {
                            (api.lilv_node_free)(name_node);
                        }
                        let sym = node_to_string(api, (api.lilv_port_get_symbol)(plugin, port))
                            .unwrap_or_else(|| format!("p{}", p_idx));

                        let mut def_node: *mut c_void = std::ptr::null_mut();
                        let mut min_node: *mut c_void = std::ptr::null_mut();
                        let mut max_node: *mut c_void = std::ptr::null_mut();
                        (api.lilv_port_get_range)(
                            plugin,
                            port,
                            &mut def_node,
                            &mut min_node,
                            &mut max_node,
                        );
                        let mut min_v = node_to_f32(api, min_node).unwrap_or(0.0);
                        let mut max_v = node_to_f32(api, max_node).unwrap_or(1.0);
                        let mut def_v = node_to_f32(api, def_node).unwrap_or(min_v);
                        if !def_node.is_null() {
                            (api.lilv_node_free)(def_node);
                        }
                        if !min_node.is_null() {
                            (api.lilv_node_free)(min_node);
                        }
                        if !max_node.is_null() {
                            (api.lilv_node_free)(max_node);
                        }

                        if (api.lilv_port_has_property)(plugin, port, rt.nodes.sample_rate) {
                            let sr_f = sample_rate as f32;
                            min_v *= sr_f;
                            max_v *= sr_f;
                            def_v *= sr_f;
                        }
                        if max_v < min_v {
                            std::mem::swap(&mut min_v, &mut max_v);
                        }
                        if !def_v.is_finite() {
                            def_v = min_v;
                        }
                        def_v = def_v.clamp(min_v, max_v);

                        let is_toggle =
                            (api.lilv_port_has_property)(plugin, port, rt.nodes.toggled);
                        let is_integer =
                            (api.lilv_port_has_property)(plugin, port, rt.nodes.integer);
                        let is_enum =
                            (api.lilv_port_has_property)(plugin, port, rt.nodes.enumeration);
                        let is_logarithmic =
                            (api.lilv_port_has_property)(plugin, port, rt.nodes.logarithmic);
                        let not_on_gui =
                            (api.lilv_port_has_property)(plugin, port, rt.nodes.not_on_gui);

                        // Extract unit symbol (e.g. "dB", "Hz", "ms", "%")
                        let mut unit = String::new();
                        let unit_nodes =
                            (api.lilv_port_get_value)(plugin, port, rt.nodes.units_unit);
                        if !unit_nodes.is_null() {
                            let u_it = (api.lilv_nodes_begin)(unit_nodes);
                            if !(api.lilv_nodes_is_end)(unit_nodes, u_it) {
                                let u_node = (api.lilv_nodes_get)(unit_nodes, u_it);
                                let sym_node = (api.lilv_world_get)(
                                    rt.world,
                                    u_node,
                                    rt.nodes.units_symbol,
                                    std::ptr::null(),
                                );
                                if let Some(s) = node_to_string(api, sym_node) {
                                    unit = s;
                                }
                                if !sym_node.is_null() {
                                    (api.lilv_node_free)(sym_node);
                                }
                            }
                            (api.lilv_nodes_free)(unit_nodes);
                        }

                        // Extract scale points (discrete choice labels)
                        let mut scale_points: Vec<(f32, String)> = Vec::new();
                        let sp_list = (api.lilv_port_get_scale_points)(plugin, port);
                        if !sp_list.is_null() {
                            let mut sp_it = (api.lilv_scale_points_begin)(sp_list);
                            while !(api.lilv_scale_points_is_end)(sp_list, sp_it) {
                                let sp = (api.lilv_scale_points_get)(sp_list, sp_it);
                                sp_it = (api.lilv_scale_points_next)(sp_list, sp_it);
                                if !sp.is_null() {
                                    let val = node_to_f32(api, (api.lilv_scale_point_get_value)(sp));
                                    let lbl =
                                        node_to_string(api, (api.lilv_scale_point_get_label)(sp));
                                    if let (Some(v), Some(l)) = (val, lbl) {
                                        scale_points.push((v, l));
                                    }
                                }
                            }
                            (api.lilv_scale_points_free)(sp_list);
                        }
                        scale_points
                            .sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));

                        let kind = if is_toggle {
                            "toggle".to_string()
                        } else if (is_enum || is_integer) && scale_points.len() >= 2 {
                            "choice".to_string()
                        } else {
                            "continuous".to_string()
                        };

                        // Even hidden/notOnGUI control input ports MUST still be connected with their
                        // default value; we simply keep them in ctrl_in_vals (and only skip exposing if needed).
                        let _ = not_on_gui;
                        ctrl_in_vals_vec.push(def_v);
                        ctrl_params.push(Lv2ControlParam {
                            port_index: p_idx,
                            symbol: sym,
                            name: p_name,
                            min: min_v,
                            max: max_v,
                            default_val: def_v,
                            unit,
                            is_toggle,
                            is_integer,
                            is_logarithmic,
                            kind,
                            scale_points,
                        });
                    } else if is_out {
                        ctrl_out_ports.push(p_idx);
                    }
                } else if (api.lilv_port_is_a)(plugin, port, rt.nodes.atom_port) {
                    if is_in {
                        atom_in_ports.push(p_idx);
                    } else if is_out {
                        atom_out_ports.push(p_idx);
                    }
                } else if (api.lilv_port_is_a)(plugin, port, rt.nodes.cv_port) {
                    cv_ports.push(p_idx);
                } else if !(api.lilv_port_has_property)(plugin, port, rt.nodes.connection_optional) {
                    // Connect unknown non-optional ports to a safe scratch buffer
                    cv_ports.push(p_idx);
                }
            }
        }

        // Release world lock before activating / running plugin
        drop(rt);

        let mut ctrl_in_vals = ctrl_in_vals_vec.into_boxed_slice();
        let mut ctrl_out_vals = vec![0.0f32; ctrl_out_ports.len()].into_boxed_slice();

        let atom_seq_urid = urid_map_str(LV2_ATOM_SEQUENCE);
        let atom_chunk_urid = urid_map_str(LV2_ATOM_CHUNK);

        let mut atom_in_bufs: Vec<Box<[u64]>> = Vec::with_capacity(atom_in_ports.len());
        for _ in &atom_in_ports {
            let mut buf = vec![0u64; 16].into_boxed_slice();
            let u32s = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u32, 4) };
            u32s[0] = 8; // sizeof(LV2_Atom_Sequence_Body)
            u32s[1] = atom_seq_urid;
            u32s[2] = 0;
            u32s[3] = 0;
            atom_in_bufs.push(buf);
        }

        let mut atom_out_bufs: Vec<(u32, Box<[u64]>)> = Vec::with_capacity(atom_out_ports.len());
        for &p_idx in &atom_out_ports {
            let mut buf = vec![0u64; 1024].into_boxed_slice(); // 8192 bytes
            let u32s = unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u32, 2) };
            u32s[0] = 8192 - 8;
            u32s[1] = atom_chunk_urid;
            atom_out_bufs.push((p_idx, buf));
        }

        let mut cv_bufs: Vec<Box<[f32]>> = (0..cv_ports.len())
            .map(|_| vec![0.0f32; max_block].into_boxed_slice())
            .collect();

        let mut in_l_buf = vec![0.0f32; max_block].into_boxed_slice();
        let mut in_r_buf = vec![0.0f32; max_block].into_boxed_slice();
        let mut out_l_buf = vec![0.0f32; max_block].into_boxed_slice();
        let mut out_r_buf = vec![0.0f32; max_block].into_boxed_slice();
        let mut zero_buf = vec![0.0f32; max_block].into_boxed_slice();
        let mut sink_buf = vec![0.0f32; max_block].into_boxed_slice();

        // Connect all ports to their pinned buffers
        unsafe {
            let desc = &*(*instance).lv2_descriptor;
            let handle = (*instance).lv2_handle;
            if let Some(connect) = desc.connect_port {
                for (i, &p_idx) in audio_in_ports.iter().enumerate() {
                    let ptr = match i {
                        0 => in_l_buf.as_mut_ptr(),
                        1 => in_r_buf.as_mut_ptr(),
                        _ => zero_buf.as_mut_ptr(),
                    };
                    connect(handle, p_idx, ptr as *mut c_void);
                }
                for (i, &p_idx) in audio_out_ports.iter().enumerate() {
                    let ptr = match i {
                        0 => out_l_buf.as_mut_ptr(),
                        1 => out_r_buf.as_mut_ptr(),
                        _ => sink_buf.as_mut_ptr(),
                    };
                    connect(handle, p_idx, ptr as *mut c_void);
                }
                for (i, param) in ctrl_params.iter().enumerate() {
                    connect(
                        handle,
                        param.port_index,
                        &mut ctrl_in_vals[i] as *mut f32 as *mut c_void,
                    );
                }
                for (i, &p_idx) in ctrl_out_ports.iter().enumerate() {
                    connect(handle, p_idx, &mut ctrl_out_vals[i] as *mut f32 as *mut c_void);
                }
                for (i, &p_idx) in atom_in_ports.iter().enumerate() {
                    connect(handle, p_idx, atom_in_bufs[i].as_mut_ptr() as *mut c_void);
                }
                for (p_idx, buf) in &mut atom_out_bufs {
                    connect(handle, *p_idx, buf.as_mut_ptr() as *mut c_void);
                }
                for (i, &p_idx) in cv_ports.iter().enumerate() {
                    connect(handle, p_idx, cv_bufs[i].as_mut_ptr() as *mut c_void);
                }
            }
        }

        // Check for optional LV2 worker interface and spawn dedicated non-RT worker thread if used
        let worker_iface: Option<*const Lv2WorkerInterface> = unsafe {
            let desc = &*(*instance).lv2_descriptor;
            desc.extension_data.and_then(|ext_fn| {
                let cs = CString::new(LV2_WORKER_INTERFACE_URI).unwrap();
                let ptr = ext_fn(cs.as_ptr());
                if ptr.is_null() {
                    None
                } else {
                    Some(ptr as *const Lv2WorkerInterface)
                }
            })
        };

        let worker_alive = Arc::new(AtomicBool::new(true));
        let worker_thread = if let Some(iface_ptr) = worker_iface {
            let shared = features.worker_shared.clone();
            let lv2_handle_usize = unsafe { (*instance).lv2_handle as usize };
            let iface_usize = iface_ptr as usize;
            let alive = worker_alive.clone();
            std::thread::Builder::new()
                .name("rig-lv2-worker".into())
                .spawn(move || {
                    let iface = unsafe { &*(iface_usize as *const Lv2WorkerInterface) };
                    let respond_handle = Arc::as_ptr(&shared) as *mut c_void;
                    loop {
                        let job = {
                            let Ok(mut guard) = shared.pending_jobs.lock() else {
                                break;
                            };
                            while guard.0.is_empty() && !guard.1 && alive.load(Ordering::Acquire) {
                                guard = match shared.cv.wait(guard) {
                                    Ok(g) => g,
                                    Err(_) => return,
                                };
                            }
                            if guard.1 || !alive.load(Ordering::Acquire) {
                                break;
                            }
                            guard.0.pop_front()
                        };
                        if let (Some(bytes), Some(work_fn)) = (job, iface.work) {
                            unsafe {
                                work_fn(
                                    lv2_handle_usize as *mut c_void,
                                    lv2_worker_respond_cb,
                                    respond_handle,
                                    bytes.len() as u32,
                                    bytes.as_ptr() as *const c_void,
                                );
                            }
                        }
                    }
                })
                .ok()
        } else {
            None
        };

        // Activate plugin
        unsafe {
            let desc = &*(*instance).lv2_descriptor;
            if let Some(activate) = desc.activate {
                activate((*instance).lv2_handle);
            }
        }

        Ok(Self {
            instance,
            audio_in_ports,
            audio_out_ports,
            ctrl_params,
            ctrl_in_vals,
            _ctrl_out_vals: ctrl_out_vals,
            _atom_in_bufs: atom_in_bufs,
            atom_out_bufs,
            _cv_bufs: cv_bufs,
            max_block,
            in_l_buf,
            in_r_buf,
            out_l_buf,
            out_r_buf,
            _zero_buf: zero_buf,
            _sink_buf: sink_buf,
            atom_chunk_urid,
            worker_iface,
            worker_thread,
            worker_alive,
            features,
        })
    }

    fn drain_worker_responses(&mut self) {
        let Some(iface_ptr) = self.worker_iface else {
            return;
        };
        let mut resp_guard = match self.features.worker_shared.responses.try_lock() {
            Some(g) => g,
            None => return,
        };
        if resp_guard.is_empty() {
            return;
        }
        let iface = unsafe { &*iface_ptr };
        let handle = unsafe { (*self.instance).lv2_handle };
        while let Some(body) = resp_guard.pop_front() {
            if let Some(resp_fn) = iface.work_response {
                unsafe {
                    resp_fn(handle, body.len() as u32, body.as_ptr() as *const c_void);
                }
            }
        }
        drop(resp_guard);
        if let Some(end_run) = iface.end_run {
            unsafe {
                end_run(handle);
            }
        }
    }
}

impl Drop for Lv2Processor {
    fn drop(&mut self) {
        // 1. Stop worker thread strictly before touching/freeing the LV2 handle
        self.worker_alive.store(false, Ordering::Release);
        if let Ok(mut guard) = self.features.worker_shared.pending_jobs.lock() {
            guard.1 = true;
            self.features.worker_shared.cv.notify_all();
        }
        if let Some(th) = self.worker_thread.take() {
            let _ = th.join();
        }

        // 2. Deactivate and free LilvInstance under global runtime lock
        if !self.instance.is_null() {
            unsafe {
                let desc = &*(*self.instance).lv2_descriptor;
                if let Some(deactivate) = desc.deactivate {
                    deactivate((*self.instance).lv2_handle);
                }
            }
            if let Some(rt_mutex) = lilv_runtime() {
                let rt = rt_mutex.lock();
                unsafe {
                    (rt.api.lilv_instance_free)(self.instance);
                }
            }
            self.instance = std::ptr::null_mut();
        }
    }
}

impl AudioProcessor for Lv2Processor {
    fn process(&mut self, in_l: &[f32], in_r: &[f32], out_l: &mut [f32], out_r: &mut [f32]) {
        let total = in_l.len().min(in_r.len()).min(out_l.len()).min(out_r.len());
        if total == 0 || self.instance.is_null() {
            return;
        }

        let is_mono_in = self.audio_in_ports.len() == 1;
        let is_mono_out = self.audio_out_ports.len() == 1;

        let mut offset = 0;
        while offset < total {
            let chunk = (total - offset).min(self.max_block);

            // Reset output Atom buffer capacities before run()
            for (_, buf) in &mut self.atom_out_bufs {
                let u32s =
                    unsafe { std::slice::from_raw_parts_mut(buf.as_mut_ptr() as *mut u32, 2) };
                u32s[0] = (buf.len() * 8 - 8) as u32;
                u32s[1] = self.atom_chunk_urid;
            }

            if is_mono_in {
                for i in 0..chunk {
                    self.in_l_buf[i] = 0.5 * (in_l[offset + i] + in_r[offset + i]);
                }
            } else {
                self.in_l_buf[..chunk].copy_from_slice(&in_l[offset..offset + chunk]);
                self.in_r_buf[..chunk].copy_from_slice(&in_r[offset..offset + chunk]);
            }

            self.drain_worker_responses();

            unsafe {
                let desc = &*(*self.instance).lv2_descriptor;
                if let Some(run_fn) = desc.run {
                    run_fn((*self.instance).lv2_handle, chunk as u32);
                }
            }

            if is_mono_out {
                for i in 0..chunk {
                    let s = self.out_l_buf[i];
                    let clean = if s.is_finite() { s } else { 0.0 };
                    out_l[offset + i] = clean;
                    out_r[offset + i] = clean;
                }
            } else {
                for i in 0..chunk {
                    let sl = self.out_l_buf[i];
                    let sr = self.out_r_buf[i];
                    out_l[offset + i] = if sl.is_finite() { sl } else { 0.0 };
                    out_r[offset + i] = if sr.is_finite() { sr } else { 0.0 };
                }
            }

            offset += chunk;
        }
    }

    fn set_param(&mut self, index: usize, value: f32) {
        if let Some(param) = self.ctrl_params.get(index) {
            self.ctrl_in_vals[index] = param.norm_to_raw(value);
        }
    }

    fn get_param(&self, index: usize) -> f32 {
        self.ctrl_params
            .get(index)
            .map(|p| p.raw_to_norm(self.ctrl_in_vals[index]))
            .unwrap_or(0.0)
    }

    fn parameters(&self) -> Vec<ParameterDescriptor> {
        self.ctrl_params
            .iter()
            .enumerate()
            .map(|(i, p)| p.to_descriptor(i, self.ctrl_in_vals[i]))
            .collect()
    }

    fn format_param_value(&self, index: usize, value: f32) -> Option<String> {
        self.ctrl_params
            .get(index)
            .map(|p| p.format_raw(p.norm_to_raw(value)))
    }

    fn get_state_b64(&self) -> Result<Option<String>> {
        let mut map: HashMap<String, f32> = HashMap::with_capacity(self.ctrl_params.len());
        for (i, p) in self.ctrl_params.iter().enumerate() {
            map.insert(p.symbol.clone(), self.ctrl_in_vals[i]);
        }
        let json = serde_json::to_vec(&map)?;
        Ok(Some(base64::engine::general_purpose::STANDARD.encode(json)))
    }

    fn set_state_b64(&mut self, b64: &str) -> Result<()> {
        let bytes = base64::engine::general_purpose::STANDARD.decode(b64.trim())?;
        let map: HashMap<String, f32> = serde_json::from_slice(&bytes)?;
        for (i, p) in self.ctrl_params.iter().enumerate() {
            if let Some(&raw) = map.get(&p.symbol) {
                if raw.is_finite() {
                    self.ctrl_in_vals[i] = raw.clamp(p.min, p.max);
                }
            }
        }
        Ok(())
    }

    fn reset(&mut self) {
        if self.instance.is_null() {
            return;
        }
        unsafe {
            let desc = &*(*self.instance).lv2_descriptor;
            if let Some(deactivate) = desc.deactivate {
                deactivate((*self.instance).lv2_handle);
            }
            if let Some(activate) = desc.activate {
                activate((*self.instance).lv2_handle);
            }
        }
    }
}
