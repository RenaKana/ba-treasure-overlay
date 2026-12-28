//! The CPU worker is always the authority for OCR and the fallback for board
//! reads. A DirectML driver failure must not take that worker down with it.
use super::*;
use windows::core::Interface;
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory1, IDXGIAdapter1, IDXGIFactory1, IDXGIFactory6, DXGI_ADAPTER_DESC1,
    DXGI_ADAPTER_FLAG_SOFTWARE, DXGI_ERROR_NOT_FOUND, DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
};

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(tag = "mode", rename_all = "lowercase")]
pub(super) enum GpuMode {
    #[default]
    Off,
    Warming {
        adapter: String,
    },
    Active {
        adapter: String,
    },
    Failed {
        reason: String,
    },
}

fn select_device(
    adapters: &[(u32, DXGI_ADAPTER_DESC1)],
    preferred: Option<windows::Win32::Foundation::LUID>,
) -> Result<(u32, String), String> {
    let (index, info) = adapters
        .iter()
        .filter(|(_, desc)| desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0)
        .max_by_key(|(i, desc)| {
            (
                Some(desc.AdapterLuid) == preferred,
                desc.DedicatedVideoMemory,
                std::cmp::Reverse(*i),
            )
        })
        .ok_or("No hardware DXGI adapter")?;
    let end = info
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(info.Description.len());
    Ok((*index, String::from_utf16_lossy(&info.Description[..end])))
}

// DirectML takes the DXGI enumeration index, not a preference-order index.
// Integrated graphics may be first even when a discrete GPU is available.
fn hardware_device() -> Result<(u32, String), String> {
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1().map_err(|e| e.to_string())?;
        let preferred = factory
            .cast::<IDXGIFactory6>()
            .ok()
            .and_then(|f| {
                f.EnumAdapterByGpuPreference::<IDXGIAdapter1>(
                    0,
                    DXGI_GPU_PREFERENCE_HIGH_PERFORMANCE,
                )
                .ok()
            })
            .and_then(|adapter| adapter.GetDesc1().ok())
            .map(|desc| desc.AdapterLuid);
        let mut adapters = Vec::new();
        for index in 0.. {
            match factory.EnumAdapters1(index) {
                Ok(device) => adapters.push((index, device.GetDesc1().map_err(|e| e.to_string())?)),
                Err(error) if error.code() == DXGI_ERROR_NOT_FOUND => break,
                Err(error) => return Err(error.to_string()),
            }
        }
        select_device(&adapters, preferred)
    }
}

struct Accelerator {
    worker: Arc<Worker>,
    adapter: String,
    active: bool,
}

impl Accelerator {
    fn stop(self) {
        // A warm-up or hung driver cannot be cancelled through the pipe. Retire
        // only this optional child. Its in-flight request can still use CPU.
        let busy = {
            let mut state = self.worker.shared.state.lock().unwrap();
            state.stopping = true;
            state.jobs.clear();
            state.deadline.is_some() || state.status.error.is_some()
        };
        if busy {
            self.worker.shared.kill_child();
        }
        self.worker.finish();
    }
}

pub struct Shadow {
    pub(super) cpu: Worker,
    gpu: Mutex<Option<Accelerator>>,
}

impl Shadow {
    pub fn new() -> Self {
        Self {
            cpu: Worker::new(None),
            gpu: Mutex::new(None),
        }
    }

    pub fn start(&self, app: &AppHandle) {
        self.cpu.start(app);
    }

    pub fn available(&self) -> bool {
        self.cpu.available()
    }

    pub fn read_count(&self, crop: &RgbaImage, deadline: Instant) -> Result<Option<u32>, String> {
        self.cpu.read_count(crop, deadline)
    }

    fn publish_gpu(&self, app: &AppHandle, mode: GpuMode) {
        let mut state = self.cpu.shared.state.lock().unwrap();
        if state.status.gpu == mode {
            return;
        }
        state.status.gpu = mode;
        state.status.revision += 1;
        let status = state.status.clone();
        drop(state);
        self.cpu.shared.publish(app, status);
    }

    pub fn set_gpu(&self, app: &AppHandle, enabled: bool) -> Result<(), String> {
        let mut slot = self.gpu.lock().unwrap();
        if self.cpu.shared.state.lock().unwrap().stopping {
            return Err("助手正在退出".into());
        }
        if !enabled {
            let old = slot.take();
            self.publish_gpu(app, GpuMode::Off);
            if let Some(gpu) = old {
                gpu.stop();
            }
        } else if slot.is_none() {
            match hardware_device() {
                Ok((id, adapter)) => {
                    self.publish_gpu(
                        app,
                        GpuMode::Warming {
                            adapter: adapter.clone(),
                        },
                    );
                    let worker = Arc::new(Worker::new(Some(id)));
                    worker.start(app);
                    *slot = Some(Accelerator {
                        worker,
                        adapter,
                        active: false,
                    });
                }
                Err(reason) => self.publish_gpu(app, GpuMode::Failed { reason }),
            }
        }
        Ok(())
    }

    // Reuse the desktop's existing 100 ms process watchdog and timeout bounds.
    // Only the current slot can signal a transition; an old child never publishes.
    pub fn monitor(&self, app: &AppHandle) {
        self.cpu.monitor(app);
        let Ok(mut slot) = self.gpu.try_lock() else {
            return;
        };
        let Some(gpu) = slot.as_mut() else { return };
        gpu.worker.monitor(app);
        let (ready, failure) = {
            let state = gpu.worker.shared.state.lock().unwrap();
            (state.status.ready, state.status.error.clone())
        };
        if let Some(reason) = failure {
            let old = slot.take().unwrap();
            self.publish_gpu(app, GpuMode::Failed { reason });
            old.stop();
        } else if ready && !gpu.active {
            gpu.active = true;
            self.publish_gpu(
                app,
                GpuMode::Active {
                    adapter: gpu.adapter.clone(),
                },
            );
        }
    }

    fn active_gpu(&self) -> Option<Arc<Worker>> {
        let slot = self.gpu.try_lock().ok()?;
        let gpu = slot.as_ref()?;
        gpu.active.then(|| Arc::clone(&gpu.worker))
    }

    fn accelerated(&self, input: &Input, wait: Duration) -> Option<Value> {
        let gpu = self.active_gpu()?;
        let generation = gpu.available_generation()?;
        let answer = gpu.infer(generation, input, wait.min(AUTO_WAIT));
        if answer.is_some() {
            let mut state = self.cpu.shared.state.lock().unwrap();
            state.status.predictions += 1;
            state.status.gpu_predictions += 1;
        }
        answer
    }

    pub fn predict(
        &self,
        image: &RgbaImage,
        raw: &crate::vision::Analysis,
        content: [f64; 4],
        counts: [Option<u32>; 3],
        remaining: Option<u32>,
        verify_remaining: bool,
        manual_deadline: Option<u64>,
        epoch: u64,
        confirmation: &mut Confirmation,
    ) -> Option<Value> {
        let mut prior = std::mem::take(confirmation);
        let generation = self.cpu.available_generation()?;
        let input = prediction_input(
            image,
            raw,
            content,
            counts,
            remaining,
            verify_remaining,
            epoch,
        )?;
        if let Some(answer) = prior.take_if_equal(generation, &input) {
            return (self.cpu.available_generation() == Some(generation)).then_some(answer);
        }
        // Reuse the original pixels on a failed GPU request. Never extend a
        // manual refresh deadline or retry a valid but ambiguous prediction.
        let budget = || {
            manual_deadline.map_or(AUTO_WAIT, |end| {
                Duration::from_millis(end.saturating_sub(crate::now_ms())).min(FRAME_TIMEOUT)
            })
        };
        let answer = self
            .accelerated(&input, budget())
            .or_else(|| self.cpu.infer(generation, &input, budget()))?;
        if self.cpu.available_generation() != Some(generation) {
            return None;
        }
        confirmation.remember(generation, input, &answer);
        Some(answer)
    }

    pub fn finish(&self) {
        let mut slot = self.gpu.lock().unwrap();
        self.cpu.shared.state.lock().unwrap().stopping = true;
        if let Some(gpu) = slot.take() {
            gpu.stop();
        }
        drop(slot);
        self.cpu.finish();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter(id: u32, memory: usize) -> DXGI_ADAPTER_DESC1 {
        let mut desc = DXGI_ADAPTER_DESC1::default();
        desc.AdapterLuid.LowPart = id;
        desc.DedicatedVideoMemory = memory;
        desc.Description[0] = (b'A' + id as u8) as u16;
        desc
    }

    #[test]
    fn prefers_hardware_and_returns_original_dxgi_index() {
        let mut software = adapter(0, 32000);
        software.Flags = DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32;
        let integrated = adapter(1, 512);
        let discrete = adapter(2, 8192);
        let cards = [(0, software), (1, integrated), (2, discrete)];
        assert!(select_device(&cards[..1], None).is_err());
        assert_eq!(select_device(&cards, None).unwrap(), (2, "C".into()));
        assert_eq!(
            select_device(&cards, Some(integrated.AdapterLuid))
                .unwrap()
                .0,
            1
        );
        assert_eq!(
            select_device(&cards, Some(software.AdapterLuid)).unwrap().0,
            2
        );
    }

    #[test]
    fn startup_and_warmup_keep_cpu_until_verified() {
        let runner = Shadow::new();
        assert!(runner.active_gpu().is_none());
        let worker = Arc::new(Worker::new(Some(0)));
        *runner.gpu.lock().unwrap() = Some(Accelerator {
            worker: worker.clone(),
            adapter: "test".into(),
            active: false,
        });
        assert!(runner.active_gpu().is_none());
        runner.gpu.lock().unwrap().as_mut().unwrap().active = true;
        assert!(Arc::ptr_eq(&runner.active_gpu().unwrap(), &worker));
        runner.gpu.lock().unwrap().take().unwrap().stop();
        assert!(!worker.available());
        assert!(runner.available() && runner.active_gpu().is_none());
    }
}
