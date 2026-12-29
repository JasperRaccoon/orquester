//! `TranscribeModel`.
use crate::compute::Lock;
use crate::errors::error;
use crate::ffi::{self, init, optional, string, strings};
use crate::native::{NativeModel, NativeSession, initialize, out_pointer};
use crate::session::Session;
use crate::types::*;
use crate::vad::VadSession;
use rt_core::{Result, blocking, c_string};
use std::cell::RefCell;
use std::rc::{Rc, Weak};
use std::sync::Arc;

/// Something `model.dispose()` disposes first.
pub(crate) trait Disposable {
    fn dispose(&self);
}
pub(crate) struct ModelInner {
    native: RefCell<Option<Arc<NativeModel>>>,
    pub lock: Rc<Lock>,
    sessions: RefCell<Vec<Weak<dyn Disposable>>>,
}
impl ModelInner {
    fn dispose(&self) {
        let Some(native) = self.native.take() else { return };
        for session in self.sessions.take() {
            if let Some(s) = session.upgrade() {
                s.dispose();
            }
        }
        self.lock.after_calls(move || drop(native));
    }
}
impl Drop for ModelInner {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// `TranscribeModel`: a loaded GGUF model. Clones are the same model; the last one dropped disposes it.
#[derive(Clone)]
pub struct TranscribeModel(pub(crate) Rc<ModelInner>);

// SAFETY, for the `unsafe` blocks here: `native.ptr` is a live model (held by `native`), the params are
// initialised by the library's own `_init`, and strings read from the model live as long as it does.
impl TranscribeModel {
    /// `TranscribeModel.load(path, options)`, off the event loop. The first load in the process also
    /// loads the native library and starts its compute backends.
    pub async fn load(path: &str, options: ModelOptions) -> Result<Self> {
        let lib = initialize().await?;
        let path = path.to_owned();
        let native = blocking(move || {
            let mut p = init(lib.f.model_load_params_init);
            if let Some(backend) = options.backend {
                p.backend = backend.raw();
            }
            p.no_mmap |= options.no_mmap;
            p.metadata_only |= options.metadata_only;
            let c_path = c_string(&path);
            let ptr = out_pointer(lib, &format!("loading model {path}"), |out| unsafe { (lib.f.model_load_file)(c_path.as_ptr(), &p, out) })?;
            if ptr.is_null() {
                return Err(error("ModelLoadError", format!("model load returned a null handle for {path}")));
            }
            Ok(Arc::new(NativeModel { lib, ptr }))
        })
        .await?;
        let inner = ModelInner { native: RefCell::new(Some(native)), lock: Rc::default(), sessions: RefCell::default() };
        Ok(Self(Rc::new(inner)))
    }
    pub(crate) fn handle(&self) -> Result<Arc<NativeModel>> {
        self.0.native.borrow().clone().ok_or_else(|| error("TranscribeError", "model has been disposed"))
    }
    fn track(&self, session: Weak<dyn Disposable>) {
        let mut sessions = self.0.sessions.borrow_mut();
        sessions.retain(|s| s.strong_count() > 0);
        sessions.push(session);
    }

    /// `model.createSession(options)`. Fails with `UnsupportedRole` on a model that does not transcribe.
    pub fn create_session(&self, options: &SessionOptions) -> Result<Session> {
        let native = self.handle()?;
        let lib = native.lib;
        let mut p = init(lib.f.session_params_init);
        if let Some(n) = options.n_threads {
            p.n_threads = n;
        }
        if let Some(kind) = options.kv_type {
            p.kv_type = kind.raw();
        }
        if let Some(n) = options.n_ctx {
            p.n_ctx = n;
        }
        let ptr = out_pointer(lib, "opening session", |out| unsafe { (lib.f.session_init)(native.ptr, &p, out) })?;
        if ptr.is_null() {
            return Err(error("TranscribeError", "session init returned a null handle"));
        }
        let session = Session::new(self.clone(), lib, NativeSession { ptr, free: lib.f.session_free, _model: native });
        self.track(session.weak());
        Ok(session)
    }
    /// `model.createVadSession(options)`. Fails with `UnsupportedRole` on a model that is no detector.
    pub fn create_vad_session(&self, options: &VadSessionOptions) -> Result<VadSession> {
        let native = self.handle()?;
        let lib = native.lib;
        let mut p = init(lib.f.vad_session_params_init);
        if let Some(n) = options.n_threads {
            p.n_threads = n;
        }
        let ptr = out_pointer(lib, "opening vad session", |out| unsafe { (lib.f.vad_session_init)(native.ptr, &p, out) })?;
        if ptr.is_null() {
            return Err(error("TranscribeError", "vad session init returned a null handle"));
        }
        let session = VadSession::new(self.clone(), lib, NativeSession { ptr, free: lib.f.vad_session_free, _model: native });
        self.track(session.weak());
        Ok(session)
    }
    /// `model.transcribe(pcm, options)`: one run in a session of its own.
    pub async fn transcribe(&self, pcm: &[f32], options: TranscribeOptions) -> Result<TranscriptionResult> {
        let session = self.create_session(&SessionOptions::default())?;
        let result = session.run(pcm, options).await;
        session.dispose();
        result
    }

    /// `model.capabilities`.
    pub fn capabilities(&self) -> Result<Capabilities> {
        let native = self.handle()?;
        let lib = native.lib;
        let mut c = init(lib.f.capabilities_init);
        lib.check(unsafe { (lib.f.model_get_capabilities)(native.ptr, &mut c) }, "reading capabilities")?;
        Ok(Capabilities {
            native_sample_rate: c.native_sample_rate,
            languages: strings(c.languages, c.n_languages),
            translate_target_languages: strings(c.translate_target_languages, c.n_translate_target_languages),
            max_timestamp_kind: TimestampKind::from_raw(c.max_timestamp_kind).unwrap_or(TimestampKind::None),
            supports_language_detect: c.supports_language_detect,
            supports_translate: c.supports_translate,
            supports_streaming: c.supports_streaming,
            supports_spec_decode: c.supports_spec_decode,
            max_audio_ms: c.max_audio_ms,
        })
    }
    /// `model.supports(feature)`.
    pub fn supports(&self, feature: Feature) -> Result<bool> {
        let native = self.handle()?;
        Ok(unsafe { (native.lib.f.model_supports)(native.ptr, feature.raw()) })
    }
    /// `model.accepts(family)`: whether it takes this family's extension; its values do not matter.
    pub fn accepts(&self, family: &FamilyExtension) -> Result<bool> {
        let native = self.handle()?;
        Ok(unsafe { (native.lib.f.model_accepts_ext_kind)(native.ptr, family.slot().raw(), family.ext_kind()) })
    }
    /// `model.roles`.
    pub fn roles(&self) -> Result<Vec<Role>> {
        let native = self.handle()?;
        let mask = unsafe { (native.lib.f.model_roles)(native.ptr) };
        Ok(Role::ALL.iter().copied().filter(|r| mask & r.raw() as u32 != 0).collect())
    }
    /// `model.vadInfo`; `UnsupportedRole` on a model that is no detector.
    pub fn vad_info(&self) -> Result<VadInfo> {
        let native = self.handle()?;
        let lib = native.lib;
        let mut info = init(lib.f.vad_info_init);
        lib.check(unsafe { (lib.f.vad_get_info)(native.ptr, &mut info) }, "reading vad info")?;
        Ok(VadInfo { sample_rate: info.sample_rate, frame_samples: info.frame_samples })
    }
    /// `model.arch`: `"whisper"`, `"parakeet"`…
    pub fn arch(&self) -> Result<String> {
        let native = self.handle()?;
        Ok(string(unsafe { (native.lib.f.model_arch)(native.ptr) }))
    }
    /// `model.variant`.
    pub fn variant(&self) -> Result<String> {
        let native = self.handle()?;
        Ok(string(unsafe { (native.lib.f.model_variant)(native.ptr) }))
    }
    /// `model.backend`: the one it runs on, as the library names it (`"CPU"`, `"Vulkan0"`).
    pub fn backend(&self) -> Result<String> {
        let native = self.handle()?;
        Ok(string(unsafe { (native.lib.f.model_backend)(native.ptr) }))
    }
    /// `model.device`: the one it runs on, with its free memory now.
    pub fn device(&self) -> Result<BackendInfo> {
        let native = self.handle()?;
        let lib = native.lib;
        let device = unsafe { (lib.f.model_device)(native.ptr) };
        if device.is_null() {
            return Err(error("TranscribeError", "model has no resolved compute device"));
        }
        let mut d: ffi::DeviceInfo = init(lib.f.device_info_init);
        lib.check(unsafe { (lib.f.device_get_info)(device, &mut d) }, "reading model device")?;
        Ok(BackendInfo {
            name: string(d.name),
            description: string(d.description),
            kind: string(d.kind),
            device_type: DeviceType::from_raw(d.device_type).unwrap_or(DeviceType::Unknown),
            device_id: optional(d.device_id),
            device_uuid: optional(d.device_uuid),
            memory_total: d.memory_total,
            memory_free: d.memory_free,
        })
    }
    /// `model.dispose()`: disposes its sessions and frees it once the calls in flight have ended. Every
    /// later use of it or of a session fails.
    pub fn dispose(&self) {
        self.0.dispose();
    }
}
