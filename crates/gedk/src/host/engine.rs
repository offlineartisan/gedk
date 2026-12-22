use super::*;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};

pub struct EngineChannel {
    pub name: String,
    pub value: f32,
}
/// Numerical engine paired with a panel, or used alone. Callbacks run in the isolated worker.
pub trait Engine: Default + 'static {
    const STATE_SCHEMA: u64 = 0;
    fn cook(
        &mut self,
        state: &HostState,
        audio: f32,
        seconds: f64,
    ) -> Result<Vec<EngineChannel>, String>;
    fn save(&self) -> Vec<f64> {
        Vec::new()
    }
    fn restore(&mut self, state: &[f64]) -> bool {
        state.is_empty()
    }
}
struct Instance<E> {
    engine: E,
    state: HostState,
    error: String,
    failed: bool,
}
impl EngineApi {
    pub const fn of<E: Engine>() -> Self {
        Self {
            size: size_of::<Self>() as u32,
            reserved: 0,
            state_schema: E::STATE_SCHEMA,
            create: Some(create::<E>),
            free: Some(free::<E>),
            cook: Some(cook::<E>),
            error: Some(error::<E>),
            save: Some(save::<E>),
            restore: Some(restore::<E>),
        }
    }
}
extern "C" fn create<E: Engine>() -> *mut c_void {
    catch_unwind(AssertUnwindSafe(|| {
        Box::into_raw(Box::new(Instance {
            engine: E::default(),
            state: HostState::default(),
            error: String::new(),
            failed: false,
        }))
        .cast()
    }))
    .unwrap_or(std::ptr::null_mut())
}
unsafe extern "C" fn free<E: Engine>(p: *mut c_void) {
    if !p.is_null() {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            // SAFETY: live create::<E> instance, destroyed exactly once.
            drop(unsafe { Box::from_raw(p.cast::<Instance<E>>()) });
        }));
    }
}
unsafe extern "C" fn cook<E: Engine>(
    p: *mut c_void,
    r: *const CookRequest,
    audio: f32,
    channels: *mut Channel,
    cap: usize,
    count: *mut usize,
) -> u32 {
    if p.is_null() || r.is_null() || channels.is_null() || count.is_null() || cap > MAX_CHANNELS {
        return 0;
    }
    // SAFETY: readable request and live exclusive instance by ABI contract.
    let (instance, r) = unsafe { (&mut *p.cast::<Instance<E>>(), &*r) };
    if !valid(r) || !audio.is_finite() || instance.failed {
        instance.error = "invalid request or failed engine".into();
        return 0;
    }
    let result = catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: borrowed request buffers by ABI contract; valid() checks bounds/nulls.
        unsafe {
            update(&mut instance.state, r);
        }
        instance.engine.cook(&instance.state, audio, r.seconds)
    }));
    match result {
        Ok(Ok(values)) if values.len() <= cap => {
            if values.iter().any(|v| {
                v.name.len() >= 64 || v.name.as_bytes().contains(&0) || !v.value.is_finite()
            }) {
                instance.error = "invalid engine channel name or non-finite value".into();
                return 0;
            }
            for (i, value) in values.iter().enumerate() {
                let mut channel = Channel {
                    value: value.value,
                    ..Default::default()
                };
                for (dst, src) in channel.name.iter_mut().zip(value.name.bytes()) {
                    *dst = src as c_char;
                }
                // SAFETY: host owns cap writable channels, values.len() <= cap.
                unsafe {
                    *channels.add(i) = channel;
                }
            }
            // SAFETY: count is writable by ABI contract.
            unsafe {
                *count = values.len();
            }
            1
        }
        Ok(Ok(_)) => {
            instance.error = "too many engine channels".into();
            0
        }
        Ok(Err(e)) => {
            instance.error = e;
            0
        }
        Err(_) => {
            instance.error = "engine panicked".into();
            instance.failed = true;
            0
        }
    }
}
unsafe extern "C" fn error<E: Engine>(p: *const c_void, out: *mut c_char, cap: usize) -> u32 {
    if p.is_null() {
        return 0;
    }
    // SAFETY: live instance and writable buffer by ABI contract.
    unsafe { write_text(&(*p.cast::<Instance<E>>()).error, out, cap) }
}
unsafe extern "C" fn save<E: Engine>(p: *const c_void, out: *mut f64, cap: usize) -> usize {
    if p.is_null() || out.is_null() || cap > MAX_STATE {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: live instance by ABI contract.
        let state = unsafe { &*p.cast::<Instance<E>>() }.engine.save();
        if state.len() > cap {
            return cap.saturating_add(1);
        }
        // SAFETY: cap writable numbers, length checked above.
        unsafe {
            std::ptr::copy_nonoverlapping(state.as_ptr(), out, state.len());
        }
        state.len()
    }))
    .unwrap_or(0)
}
unsafe extern "C" fn restore<E: Engine>(p: *mut c_void, values: *const f64, count: usize) -> u32 {
    if p.is_null() || count > MAX_STATE || (count > 0 && values.is_null()) {
        return 0;
    }
    catch_unwind(AssertUnwindSafe(|| {
        // SAFETY: exclusive live instance and readable values by ABI contract.
        unsafe {
            (&mut *p.cast::<Instance<E>>())
                .engine
                .restore(slice(values, count))
                .into()
        }
    }))
    .unwrap_or(0)
}
