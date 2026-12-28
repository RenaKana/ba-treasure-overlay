//! Local model predictions and HUD count recognition.
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::VecDeque,
    io::{BufRead, BufReader, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Arc, Condvar, Mutex},
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};
mod native_lane;
mod acceleration;
use acceleration::GpuMode;
pub use acceleration::Shadow;
mod model_frame;
use model_frame::{Confirmation, Input, Pixels};
pub use native_lane::{needs_fallback, primary, Lane};

// Three pending full-resolution captures are ~95 MiB at 4K. Prefer a new
// observation to leaving the final board stuck behind older transitions.
const QUEUE: usize = 3;
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const FRAME_TIMEOUT: Duration = Duration::from_secs(10);
pub(crate) const AUTO_WAIT: Duration = Duration::from_millis(1500);
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Clone, Default, Serialize)]
pub struct Status {
    revision: u64,
    ready: bool,
    predictions: u64,
    gpu_predictions: u64,
    gpu: GpuMode,
    compared: u64,
    saved: u64,
    skipped: u64,
    error: Option<String>,
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "lowercase")]
enum Reply {
    Ready { provider: Option<String> },
    Prediction { result: Value },
    Count { result: Value },
    Match,
    Repeat,
    Saved,
    Skipped,
    Error { message: String },
}

struct Job {
    packet: Value,
    image: Pixels,
    answer: Option<std::sync::mpsc::Sender<Value>>,
}

#[derive(Default)]
struct State {
    jobs: VecDeque<Job>,
    stopping: bool,
    generation: u64,
    deadline: Option<Instant>,
    status: Status,
}

#[derive(Default)]
struct Shared {
    directml: Option<u32>,
    state: Mutex<State>,
    wake: Condvar,
    child: Mutex<Option<Child>>,
}

struct Worker {
    shared: Arc<Shared>,
    root: PathBuf,
    thread: Mutex<Option<JoinHandle<()>>>,
    restart_gate: Mutex<()>,
}

impl Shared {
    // Only the primary worker publishes the combined status. An accelerator
    // startup/error must never look like a stopped CPU reader to the UI.
    fn publish(&self, app: &AppHandle, status: Status) {
        if self.directml.is_none() {
            let _ = app.emit_to("main", "ml-shadow-state", status);
        }
    }

    fn fail(&self, app: &AppHandle, message: String) {
        self.set_failure(app, message, false);
    }

    fn set_failure(&self, app: &AppHandle, message: String, replace: bool) {
        let status = {
            let mut s = self.state.lock().unwrap();
            if s.status.error.is_some() && !replace {
                return;
            }
            s.status.skipped += s.jobs.len() as u64;
            s.jobs.clear();
            s.status.ready = false;
            s.status.error = Some(message);
            s.status.revision += 1;
            s.deadline = None;
            self.wake.notify_all();
            s.status.clone()
        };
        self.publish(app, status);
    }

    fn wait_ready(&self, deadline: Instant) -> Result<(), String> {
        let mut s = self.state.lock().unwrap();
        loop {
            if s.stopping {
                return Err("助手正在退出".into());
            }
            if let Some(error) = &s.status.error {
                return Err(error.clone());
            }
            if s.status.ready {
                return Ok(());
            }
            let wait = deadline.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                return Err(startup_timeout());
            }
            s = self.wake.wait_timeout(s, wait).unwrap().0;
        }
    }

    fn next(&self) -> Option<Job> {
        let mut s = self.state.lock().unwrap();
        while !s.stopping && s.status.error.is_none() && s.jobs.is_empty() {
            s = self.wake.wait(s).unwrap();
        }
        let job = s.jobs.pop_front()?;
        s.deadline = Some(Instant::now() + FRAME_TIMEOUT);
        Some(job)
    }

    fn run(
        &self,
        app: &AppHandle,
        mut input: ChildStdin,
        output: ChildStdout,
    ) -> Result<(), String> {
        let mut output = BufReader::new(output);
        let mut line = String::new();
        let mut answer: Option<std::sync::mpsc::Sender<Value>> = None;
        loop {
            line.clear();
            let n = output.read_line(&mut line).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("模型进程意外关闭".into());
            }
            let reply = serde_json::from_str(&line).map_err(|e| format!("模型响应无效：{e}"))?;
            let status = {
                let mut s = self.state.lock().unwrap();
                if s.status.error.is_some() {
                    return Ok(());
                }
                let notify = matches!(reply, Reply::Ready { .. });
                match reply {
                    Reply::Error { message } => return Err(message),
                    Reply::Ready { provider } if !s.status.ready => {
                        if self.directml.is_some() && provider.as_deref() != Some("DmlExecutionProvider") {
                            return Err("DirectML provider did not confirm GPU warm-up".into());
                        }
                        s.status.ready = true;
                        self.wake.notify_all();
                    }
                    Reply::Count { result } if s.status.ready => {
                        let tx = answer.take().ok_or("数量响应没有对应图片")?;
                        let _ = tx.send(result);
                    }
                    Reply::Prediction { result } if s.status.ready => {
                        let tx = answer.take().ok_or("模型响应没有对应帧")?;
                        s.status.predictions += 1;
                        let _ = tx.send(result);
                    }
                    Reply::Skipped if s.status.ready => s.status.skipped += 1,
                    Reply::Saved | Reply::Match | Reply::Repeat if s.status.ready => {
                        s.status.compared += 1;
                        if matches!(reply, Reply::Saved) {
                            s.status.saved += 1
                        }
                    }
                    _ => return Err("模型握手或帧顺序异常".into()),
                }
                s.deadline = None;
                notify.then(|| {
                    s.status.revision += 1;
                    s.status.clone()
                })
            };
            if let Some(status) = status {
                self.publish(app, status);
            }
            let Some(job) = self.next() else {
                return Ok(());
            };
            let mut meta = serde_json::to_vec(&job.packet).map_err(|e| e.to_string())?;
            answer = job.answer;
            meta.push(b'\n');
            input
                .write_all(&meta)
                .and_then(|_| input.write_all(job.image.as_raw()))
                .map_err(|e| format!("无法发送模型输入：{e}"))?;
        }
    }

    fn kill_child(&self) {
        if let Some(child) = self.child.lock().unwrap().as_mut() {
            let _ = child.kill();
        }
    }
}

fn startup_timeout() -> String {
    format!("模型启动超时（{} 秒）", STARTUP_TIMEOUT.as_secs())
}

impl Worker {
    fn new(directml: Option<u32>) -> Self {
        let exe = std::env::current_exe().expect("executable path");
        let root = exe.parent().expect("application folder");
        Self {
            shared: Arc::new(Shared { directml, ..Shared::default() }),
            root: root.to_owned(),
            thread: Mutex::new(None),
            restart_gate: Mutex::new(()),
        }
    }

    pub fn start(&self, app: &AppHandle) {
        let mut slot = self.thread.lock().unwrap();
        if self.shared.state.lock().unwrap().stopping {
            return;
        }
        match Self::spawn(&self.shared, app, &self.root) {
            Ok((handle, _)) => *slot = Some(handle),
            Err(error) => self.shared.fail(app, error),
        }
    }

    fn restart(&self, app: &AppHandle) -> Result<(), String> {
        let _attempt = self.restart_gate.try_lock()
            .map_err(|_| "模型正在重启，请稍候".to_string())?;
        // start, monitor, restart and finish all share this lifecycle lock.
        // A delayed monitor must never kill a replacement child.
        let mut slot = self.thread.lock().unwrap();
        {
            let mut s = self.shared.state.lock().unwrap();
            if s.stopping {
                return Err("助手正在退出".into());
            }
            if s.status.error.is_none() {
                return Err("模型尚未停止，无需重启".into());
            }
            s.generation += 1;
        }
        crate::recovery::retire_for_restart(app);
        // Keep the old error sticky until both the old process and its pipe
        // thread are gone. No old callback can mutate the next generation.
        self.reap_failed_worker(&mut slot).map_err(|error| {
            self.shared.set_failure(app, error.clone(), true);
            error
        })?;
        let status = {
            let mut s = self.shared.state.lock().unwrap();
            if s.stopping {
                return Err("助手正在退出".into());
            }
            s.status.error = None;
            s.status.ready = false;
            s.status.revision += 1;
            s.status.clone()
        };
        let _ = app.emit_to("main", "ml-shadow-state", status);
        let (handle, deadline) = Self::spawn(&self.shared, app, &self.root)
            .map_err(|error| {
                self.shared.fail(app, error.clone());
                error
            })?;
        *slot = Some(handle);
        // The desktop heartbeat isn't blocked by this wait. It skips model
        // monitoring while the lifecycle lock is held, so we own the timeout.
        if let Err(error) = self.shared.wait_ready(deadline) {
            if self.shared.state.lock().unwrap().stopping {
                return Err(error);
            }
            self.shared.fail(app, error.clone());
            self.shared.kill_child();
            return Err(self.shared.state.lock().unwrap().status.error.clone().unwrap_or(error));
        }
        Ok(())
    }

    fn reap_failed_worker(&self, slot: &mut Option<JoinHandle<()>>) -> Result<(), String> {
        let until = Instant::now() + FRAME_TIMEOUT;
        {
            let mut child_slot = self.shared.child.lock().unwrap();
            if let Some(child) = child_slot.as_mut() {
                let poll = |child: &mut Child| child.try_wait()
                    .map_err(|e| format!("无法查询旧模型进程：{e}"));
                if poll(child)?.is_none() {
                    // It may exit on its own between polling and terminating.
                    if let Err(e) = child.kill() {
                        if poll(child)?.is_none() {
                            return Err(format!("无法结束旧模型进程：{e}"));
                        }
                    }
                    while poll(child)?.is_none() {
                        if Instant::now() >= until {
                            return Err("等待旧模型进程退出超时".into());
                        }
                        thread::sleep(Duration::from_millis(20));
                    }
                }
            }
            *child_slot = None;
        }
        // The pipe thread may still be unwinding after the process exits.
        if let Some(handle) = slot.as_ref() {
            while !handle.is_finished() && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
            if !handle.is_finished() {
                return Err("等待旧模型通信线程退出超时".into());
            }
            let _ = slot.take().unwrap().join();
        }
        Ok(())
    }

    fn spawn(
        shared: &Arc<Shared>,
        app: &AppHandle,
        root: &Path,
    ) -> Result<(JoinHandle<()>, Instant), String> {
        let model = root.join("model");
        let script = model.join("shadow_worker.py");
        if !script.is_file() {
            return Err(format!("缺少 {}", script.display()));
        }
        let mut command = Command::new(model.join("python/python.exe"));
        command.args(["-I", "-B", "-u"]).arg(script);
        if let Some(device) = shared.directml {
            command.arg("--directml").arg(device.to_string());
        }
        let mut child = command
            .current_dir(model)
            .env("OPENBLAS_NUM_THREADS", "1")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| format!("无法启动本地模型：{e}"))?;
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        *shared.child.lock().unwrap() = Some(child);
        let deadline = Instant::now() + STARTUP_TIMEOUT;
        shared.state.lock().unwrap().deadline = Some(deadline);
        let worker = Arc::clone(shared);
        let app = app.clone();
        thread::Builder::new()
            .name("ml-shadow".into())
            .spawn(move || {
                if let Err(error) = worker.run(&app, input, output) {
                    worker.fail(&app, error);
                    worker.kill_child();
                }
            })
            .map(|handle| (handle, deadline))
            .map_err(|e| {
                shared.kill_child();
                e.to_string()
            })
    }

    fn enqueue(
        &self,
        generation: u64,
        packet: Value,
        image: impl Into<Pixels>,
        answer: Option<std::sync::mpsc::Sender<Value>>,
    ) -> bool {
        let mut s = self.shared.state.lock().unwrap();
        if s.stopping || s.status.error.is_some() || s.generation != generation {
            return false;
        }
        if s.jobs.len() == QUEUE {
            let i = s
                .jobs
                .iter()
                .position(|job| job.answer.is_none())
                .unwrap_or(0);
            s.jobs.remove(i);
            s.status.skipped += 1;
        }
        let job = Job {
            packet,
            image: image.into(),
            answer,
        };
        if job.answer.is_some() {
            s.jobs.push_front(job);
        } else {
            s.jobs.push_back(job);
        }
        self.shared.wake.notify_one();
        true
    }

    #[cfg(test)]
    fn generation(&self) -> u64 {
        self.shared.state.lock().unwrap().generation
    }

    fn available_generation(&self) -> Option<u64> {
        let s = self.shared.state.lock().unwrap();
        (!s.stopping && s.status.error.is_none()).then_some(s.generation)
    }

    pub fn available(&self) -> bool {
        self.available_generation().is_some()
    }

    pub fn read_count(&self, crop: &RgbaImage, deadline: Instant) -> Result<Option<u32>, String> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let generation = self.available_generation().filter(|_| !wait.is_zero())
            .ok_or("数量模型当前不可用")?;
        let (tx, rx) = std::sync::mpsc::channel();
        let packet = json!({"action": "read_count", "header": {"frame_size": crop.dimensions()}});
        if !self.enqueue(generation, packet, crop.clone(), Some(tx)) {
            return Err("数量模型当前不可用".into());
        }
        let result = rx.recv_timeout(wait).map_err(|_| "数量模型未及时返回结果".to_string())?;
        if self.available_generation() != Some(generation) {
            return Err("数量模型结果已失效".into());
        }
        if let Some(error) = result["error"].as_str() {
            return Err(format!("数量模型读取失败：{error}"));
        }
        serde_json::from_value(result["value"].clone()).map_err(|_| "数量响应无效".into())
    }

    fn infer(&self, generation: u64, input: &Input, wait: Duration) -> Option<Value> {
        if wait.is_zero() {
            return None;
        }
        let (tx, rx) = std::sync::mpsc::channel();
        if !self.enqueue(generation, input.packet.clone(), input.pixels.clone(), Some(tx)) {
            return None;
        }
        let answer = match rx.recv_timeout(wait) {
            Ok(result) => result,
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
                if self.shared.directml.is_some() && wait >= AUTO_WAIT =>
            {
                let mut s = self.shared.state.lock().unwrap();
                if !s.stopping && s.status.error.is_none() {
                    s.status.error = Some("DirectML prediction timed out".into());
                    s.status.ready = false;
                    self.shared.wake.notify_all();
                }
                return None;
            }
            // An EOF or failed prediction has its own detailed reason. Do not
            // overwrite it with the timeout diagnostic while the pipe unwinds.
            Err(_) => return None,
        };
        (self.available_generation() == Some(generation)).then_some(answer)
    }

    // A crashed or stalled pipe must neither hang native capture nor keep
    // claiming to be ready. Called by the existing desktop heartbeat.
    pub fn monitor(&self, app: &AppHandle) {
        let Ok(_slot) = self.thread.try_lock() else { return };
        let expired = {
            let s = self.shared.state.lock().unwrap();
            if s.stopping || s.status.error.is_some() {
                return;
            }
            s.deadline.is_some_and(|d| Instant::now() >= d).then(|| {
                if s.status.ready {
                    format!("模型响应超时（{} 秒）", FRAME_TIMEOUT.as_secs())
                } else {
                    startup_timeout()
                }
            })
        };
        if let Some(message) = expired {
            self.shared.fail(app, message);
            self.shared.kill_child();
        } else if let Some(Ok(Some(code))) = self
            .shared
            .child
            .lock()
            .unwrap()
            .as_mut()
            .map(Child::try_wait)
        {
            self.shared.fail(app, format!("模型已退出（{code}）"));
        }
    }

    pub fn finish(&self) {
        self.shared.state.lock().unwrap().stopping = true;
        self.shared.wake.notify_all();
        let mut slot = self.thread.lock().unwrap();
        let until = Instant::now() + FRAME_TIMEOUT;
        if let Some(handle) = slot.take() {
            while !handle.is_finished() && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
            if !handle.is_finished() {
                self.shared.kill_child();
            }
            let _ = handle.join();
        }
        // Dropping the input pipe signals normal EOF to the local interpreter.
        if let Some(mut child) = self.shared.child.lock().unwrap().take() {
            while matches!(child.try_wait(), Ok(None)) && Instant::now() < until {
                thread::sleep(Duration::from_millis(20));
            }
            if !matches!(child.try_wait(), Ok(Some(_))) {
                let _ = child.kill();
            }
            let _ = child.wait();
        }
    }
}

/// Do not pass a JPEG preview, a projection, or a prior frame's values. A
/// measured board may be rejected by the native counter check. Let the model
/// independently classify its pixels rather than inheriting that rejection.
fn prediction_input(
    image: &RgbaImage,
    raw: &super::vision::Analysis,
    content: [f64; 4],
    counts: [Option<u32>; 3],
    remaining: Option<u32>,
    verify_remaining: bool,
    epoch: u64,
) -> Option<Input> {
    let board = raw.board?;
    let packet = json!({"action":"predict","header":{
        "board":board,"content_rect_px":content,"frame_size":[image.width(),image.height()],
        "shapes":raw.shapes,"counts":counts,"finish":raw.finish,"remaining":remaining,"present":true,
        "verify_remaining":verify_remaining
    }});
    Input::pack(image, board, content, epoch, packet)
}

#[tauri::command]
pub fn ml_status(app: AppHandle) -> Status {
    app.state::<Shadow>()
        .cpu
        .shared
        .state
        .lock()
        .unwrap()
        .status
        .clone()
}

#[tauri::command]
pub async fn model_startup_status(app: AppHandle) -> Result<Status,String> {
    // WebView2 may query the initial state before setup. During window
    // creation even a subscribed view can miss an immediate startup error.
    tauri::async_runtime::spawn_blocking(move || {
        let wait = app.state::<Shadow>().cpu.shared.wait_ready(Instant::now() + STARTUP_TIMEOUT);
        let status = ml_status(app);
        if !status.ready && status.error.is_none() {
            wait?;
        }
        Ok(status)
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn set_gpu_acceleration(app: AppHandle, enabled: bool) -> Result<Status, String> {
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<Shadow>().set_gpu(&app, enabled)?;
        Ok(ml_status(app))
    }).await.map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn restart_model(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        let shadow = app.state::<Shadow>();
        shadow.cpu.restart(&app)
    })
    .await
    .map_err(|e| format!("无法执行模型重启：{e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_board_observations_go_to_the_model_and_no_preview_is_sent() {
        let frame = image::open("tests/fixtures/vision-full-watergun.png").unwrap().into_rgba8();
        let mut recognizer = crate::vision::Recognizer::new();
        let content = recognizer.locate_content(&frame).unwrap();
        let counts = [Some(1), Some(5), Some(2)];
        let mut raw = recognizer.analyze_completed_snapshot(&frame, None, Some(36), counts);
        let observe = |a: &crate::vision::Analysis| {
            prediction_input(&frame, a, content, counts, Some(36), true, 8)
        };
        let input = observe(&raw).unwrap();
        let meta = &input.packet;
        assert_eq!(meta["action"], "predict");
        assert_eq!(meta["header"]["counts"], json!([1, 5, 2]));
        assert_eq!(meta["header"]["frame_size"], json!(frame.dimensions()));
        assert_eq!(meta["header"]["verify_remaining"], true);
        assert!(meta["header"].get("cells").is_none());
        assert!(meta.get("native").is_none() && meta.get("frame_url").is_none());
        assert_eq!(meta["regions"].as_array().unwrap().len(), 4);
        raw.present = false;
        raw.cells.fill("uncertain".into());
        assert!(observe(&raw).unwrap() == input);
        raw.board = None;
        assert!(observe(&raw).is_none());
    }

    fn dummy_worker() -> Worker {
        Worker {
            shared: Arc::new(Shared::default()),
            root: PathBuf::new(),
            thread: Mutex::new(None),
            restart_gate: Mutex::new(()),
        }
    }

    #[test]
    fn startup_wait_requires_a_ready_handshake_or_returns_the_failure() {
        let shared = Shared::default();
        assert_eq!(shared.wait_ready(Instant::now()).unwrap_err(), startup_timeout());
        shared.state.lock().unwrap().status.error = Some("model load failed".into());
        assert_eq!(shared.wait_ready(Instant::now()).unwrap_err(), "model load failed");
        let mut s = shared.state.lock().unwrap();
        s.status.error = None;
        s.status.ready = true;
        drop(s);
        assert!(shared.wait_ready(Instant::now()).is_ok());
    }

    #[test]
    fn queued_request_from_retired_model_generation_is_rejected() {
        let worker = dummy_worker();
        let old = worker.generation();
        worker.shared.state.lock().unwrap().generation += 1;
        let (tx, rx) = std::sync::mpsc::channel();
        assert!(!worker.enqueue(old, json!({}), RgbaImage::new(1, 1), Some(tx)));
        assert_eq!(rx.try_recv(), Err(std::sync::mpsc::TryRecvError::Disconnected));
        assert!(worker.shared.state.lock().unwrap().jobs.is_empty());
        assert!(worker.enqueue(worker.generation(), json!({}), RgbaImage::new(1, 1), None));
    }

    #[test]
    fn reap_failed_worker_finishes_its_owned_process_and_pipe_thread() {
        let worker = dummy_worker();
        let mut child = Command::new("cmd.exe")
            .args(["/d", "/q", "/c", "set /p line="])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        assert!(child.try_wait().unwrap().is_none());
        let input = child.stdin.take().unwrap();
        let output = child.stdout.take().unwrap();
        *worker.shared.child.lock().unwrap() = Some(child);
        let mut slot = Some(thread::spawn(move || {
            let _input = input;
            let _ = BufReader::new(output).read_line(&mut String::new());
        }));
        worker.reap_failed_worker(&mut slot).unwrap();
        assert!(slot.is_none());
        assert!(worker.shared.child.lock().unwrap().is_none());
    }

    #[test]
    fn overload_keeps_the_latest_complete_frame_and_counts_the_skip() {
        let worker = dummy_worker();
        for n in 0..=QUEUE {
            worker.enqueue(
                worker.generation(),
                json!({"n":n}),
                RgbaImage::from_pixel(1, 1, image::Rgba([n as u8, 0, 0, 255])),
                None,
            );
        }
        assert_eq!(worker.shared.state.lock().unwrap().status.skipped, 1);
        worker.finish();
        for n in 1..=QUEUE {
            let job = worker.shared.next().unwrap();
            assert_eq!(job.packet["n"], n);
            assert_eq!(job.image.as_raw()[0], n as u8);
        }
        assert!(worker.shared.next().is_none());
    }
}
