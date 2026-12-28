//! A stationary WGC surface may stop sending events. Only for a pending
//! manual request, ask the same window for a fresh frame. Never count the
//! cached preview twice or wake a paused/idle session.
use super::*;
use std::sync::mpsc;

struct Sample {
    app: tauri::AppHandle,
    id: u64,
    generation: u64,
    hwnd: i64,
    deadline: u64,
    done: mpsc::Sender<()>,
}

fn needs_frame(s: &Session, now: u64) -> bool {
    s.refresh_deadline_ms.is_some_and(|end| now < end)
        && now.saturating_sub(s.last_frame_ms.max(s.started_ms)) >= 2 * FRAME_INTERVAL_MS
        && !s.paused
        && s.cover_selection.is_none()
        && s.hwnd != 0
        && !s.capture.failed
        && !s.capture.pending
        && s.capture.rebuilding.is_none()
}

impl GraphicsCaptureApiHandler for Sample {
    type Flags = Self;
    type Error = NativeError;

    fn new(ctx: Context<Self>) -> Result<Self, NativeError> {
        Ok(ctx.flags)
    }

    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), NativeError> {
        let state = self.app.state::<AppState>();
        let callback = state
            .control
            .lock()
            .unwrap()
            .as_ref()
            .filter(|c| c.session_id == self.id && c.generation == self.generation)
            .map(|c| c.control.callback());
        if let Some(callback) = callback {
            // Serialize with the normal WGC callback, without waiting for
            // an analysis already underway. Revalidate after acquiring it.
            if let Some(mut reader) = callback.try_lock() {
                let current = {
                    let s = state.session.lock().unwrap();
                    capture_current(&s, self.id, self.generation, self.hwnd)
                        && s.refresh_deadline_ms == Some(self.deadline)
                        && needs_frame(&s, now_ms())
                };
                if current {
                    reader.on_frame_arrived(frame, control)?;
                }
            }
        }
        let _ = self.done.send(());
        Ok(())
    }
}

pub(super) fn sample_if_idle(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let (sample, rx) = {
        let s = state.session.lock().unwrap();
        if !needs_frame(&s, now_ms()) || window_minimized(s.hwnd) {
            return;
        }
        // A long prediction may also mean no heartbeat. It is not a
        // missing frame, and must not start extra WGC sessions.
        let Some(callback) = state
            .control
            .lock()
            .unwrap()
            .as_ref()
            .map(|c| c.control.callback())
        else {
            return;
        };
        if callback.try_lock().is_none() || state.sampling_manual.swap(true, Ordering::AcqRel) {
            return;
        }
        let (done, rx) = mpsc::channel();
        (
            Sample {
                app: app.clone(),
                id: s.id,
                generation: s.capture.generation,
                hwnd: s.hwnd,
                deadline: s.refresh_deadline_ms.unwrap(),
                done,
            },
            rx,
        )
    };
    let handle = app.clone();
    std::thread::spawn(move || {
        let deadline = sample.deadline;
        match Sample::start_free_threaded(capture_settings(sample.hwnd, sample)) {
            Ok(capture) => {
                let _ = rx.recv_timeout(Duration::from_millis(deadline.saturating_sub(now_ms())));
                if let Err(error) = capture.stop() {
                    eprintln!("Manual WGC sample failed: {error}");
                }
            }
            Err(error) => eprintln!("Manual WGC start failed: {error}"),
        }
        handle
            .state::<AppState>()
            .sampling_manual
            .store(false, Ordering::Release);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn static_frame_request_expires_and_never_runs_during_idle_or_regular_capture() {
        let mut s = Session {
            hwnd: 123,
            ..Default::default()
        };
        assert!(!needs_frame(&s, 1500));
        begin_manual_refresh(&mut s, 1200).unwrap();
        assert!(!needs_frame(&s, 1400));
        assert!(needs_frame(&s, 1600));
        s.last_frame_ms = 1590;
        assert!(!needs_frame(&s, 1600));
        assert!(!needs_frame(&s, 16200));
        settings_changed(&mut s);
        assert!(!needs_frame(&s, 2000));
    }
}
