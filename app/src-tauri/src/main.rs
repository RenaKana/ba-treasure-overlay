#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]
mod ocr;
mod board_review;
use board_review::BoardReview;
mod frame_evidence;
mod recovery;
use frame_evidence::FrameChange;
mod launch_target;
mod ml_shadow;
mod preview;
mod overlay_transition;
mod obs_capture;
mod manual_frame;
mod registration;
mod vision;
use vision::cover_reference::{self, CoverSample, SAMPLE_SIZE};
mod geometry_state;
use geometry_state::{CaptureLifecycle, GeometryState, WindowGeometry};
mod performance_state;
use performance_state::{PreviewKey, PreviewThrottle, WindowPresentation, FRAME_INTERVAL_MS};

use base64::Engine;
#[cfg(test)]
use image::codecs::jpeg::JpegEncoder;
use image::RgbaImage;
use serde::{Deserialize, Serialize};
use std::{
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{Emitter, Manager, PhysicalPosition, PhysicalSize};
use windows::Win32::{
    Foundation::{HWND, RECT},
    Graphics::Dwm::{DwmGetWindowAttribute, DWMWA_EXTENDED_FRAME_BOUNDS},
    UI::HiDpi::GetDpiForWindow,
    UI::WindowsAndMessaging::{
        GetForegroundWindow, GetWindowLongPtrW, GetWindowRect, IsIconic, IsWindow,
        SetWindowLongPtrW, ShowWindow, GWL_EXSTYLE, SW_HIDE, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE,
        WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
    },
};
use windows_capture::{
    capture::{CaptureControl, Context, GraphicsCaptureApiHandler},
    frame::Frame,
    graphics_capture_api::InternalCaptureControl,
    settings::{
        ColorFormat, CursorCaptureSettings, DirtyRegionSettings, DrawBorderSettings,
        MinimumUpdateIntervalSettings, SecondaryWindowSettings, Settings,
    },
    window::Window,
};

type NativeError = Box<dyn std::error::Error + Send + Sync>;
type Control = CaptureControl<Capturer, NativeError>;
const FRAME_STALE_MS: u64 = 2500;
static COVER_TOKENS: AtomicU64 = AtomicU64::new(1);
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
struct Rect {
    x: f64,
    y: f64,
    width: f64,
    height: f64,
}
impl Rect {
    fn array(self) -> [f64; 4] {
        [self.x, self.y, self.width, self.height]
    }
    fn from(a: [f64; 4]) -> Self {
        Self {
            x: a[0],
            y: a[1],
            width: a[2],
            height: a[3],
        }
    }
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ItemSpec {
    width: u32,
    height: u32,
    remaining_count: i32,
}
#[derive(Clone, Serialize, Deserialize)]
struct Profile {
    // Legacy initial item totals are deliberately ignored during deserialization.
    board: Option<Rect>,
    #[serde(default)]
    update_mode: UpdateMode,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum UpdateMode {
    #[default]
    Manual,
    Auto,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            board: None,
            update_mode: UpdateMode::Manual,
        }
    }
}
#[derive(Clone, Serialize)]
struct CaptureState {
    recovery: recovery::View,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<BoardReview>,
    session_id: u64,
    round_epoch: u64,
    revision: u64,
    status: String,
    message: String,
    frame_url: String,
    width: u32,
    height: u32,
    /// Absolute pixels in this captured frame; all image readers share it.
    content_rect_px: Option<[f64; 4]>,
    board: Option<Rect>,
    cells: Vec<String>,
    items: Vec<ItemSpec>,
    remaining: Option<u32>,
    round: Option<String>,
    confirmed: bool,
    update_mode: UpdateMode,
    refreshing: bool,
    captured_at_ms: Option<u64>,
    completed_objects: Vec<vision::CompletedObject>,
    candidate_constraints: Vec<vision::PlacementConstraint>,
    partial_placements: Vec<InferredPlacement>,
    reference_ready: [bool; 3],
    card_fingerprints: [Option<String>; 3],
    finish: [bool; 3],
}
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct InferredPlacement {
    item_index: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}
#[derive(Clone, Serialize, Deserialize)]
struct OverlayResult {
    session_id: u64,
    round_epoch: u64,
    revision: u64,
    probabilities: Vec<f64>,
    cells: Vec<String>,
    precision: String,
    message: String,
    inferred_placements: Vec<InferredPlacement>,
    #[serde(default)]
    emphasize_best: bool,
}
#[derive(Clone, PartialEq, Serialize)]
struct OverlayState {
    client_board: Option<Rect>,
    #[serde(skip_serializing_if = "Option::is_none")]
    review: Option<BoardReview>,
    session_id: u64,
    round_epoch: u64,
    revision: u64,
    probabilities: Vec<f64>,
    cells: Vec<String>,
    precision: String,
    message: String,
    visible: bool,
    inferred_placements: Vec<InferredPlacement>,
    emphasize_best: bool,
}
#[derive(Clone, PartialEq, Serialize)]
struct RefreshControlState {
    session_id: u64,
    round_epoch: u64,
    revision: u64,
    refreshing: bool,
    enabled: bool,
    attention: bool,
    message: String,
}

struct EarlierFrame {
    image: RgbaImage,
    content: [f64; 4],
    hud: ocr::Hud,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct CoverResumeMatch {
    generation: u64,
    covered: u64,
    remaining: u32,
    counts: [u32; 3],
}

#[derive(Default)]
enum ResumeFrame {
    #[default]
    None,
    File(PathBuf),
    Earlier(EarlierFrame),
    Opening {
        seed: Arc<vision::OpenCoverSeed>,
        round: String,
        witness: Option<(CoverResumeMatch, Instant)>,
    },
}

impl ResumeFrame {
    fn opening(&self) -> Option<(Arc<vision::OpenCoverSeed>, String)> {
        match self {
            Self::Opening { seed, round, .. } => Some((Arc::clone(seed), round.clone())),
            _ => None,
        }
    }

    fn interrupt_confirmation(&mut self) {
        if let Self::Opening { witness, .. } = self {
            *witness = None;
        }
    }
}

struct RoundBadges {
    size: (u32, u32),
    shapes: Vec<[u32; 2]>,
    artwork: [Option<String>; 3],
}

struct Session {
    activity: vision::activity::Tracker,
    recovery: recovery::Tracker,
    id: u64,
    round_epoch: u64,
    revision: u64,
    hwnd: i64,
    paused: bool,
    visible: bool,
    confirmed: bool,
    profile: Profile,
    items: Vec<ItemSpec>,
    round_badges: Option<RoundBadges>,
    recognizer: Arc<Mutex<vision::Recognizer>>,
    resume: ResumeFrame,
    resume_note: Option<String>,
    cover_samples: Vec<CoverSample>,
    cover_candidates: Option<CoverCandidates>,
    cover_selection: Option<CoverCandidates>,
    latest: Option<CaptureState>,
    result: Option<OverlayResult>,
    transition: Option<overlay_transition::Transition>,
    checking_pixels: bool,
    calculating: bool,
    pending: String,
    pending_frames: u32,
    published: String,
    round: Option<String>,
    pending_round: Option<String>,
    round_reads: u32,
    remaining: Option<u32>,
    started_ms: u64,
    last_frame_ms: u64,
    refresh_deadline_ms: Option<u64>,
    full_cover_reads: u32,
    seen_opened: bool,
    analysis_ms: u64,
    geometry: GeometryState,
    capture: CaptureLifecycle,
    no_frame_error_reported: bool,
}
fn unread_items() -> Vec<ItemSpec> {
    vec![
        ItemSpec {
            width: 0,
            height: 0,
            remaining_count: -1
        };
        3
    ]
}
impl Default for Session {
    fn default() -> Self {
        Self {
            id: 0,
            round_epoch: 0,
            revision: 0,
            hwnd: 0,
            paused: false,
            visible: true,
            confirmed: false,
            profile: Profile::default(),
            items: unread_items(),
            activity: Default::default(),
            recovery: Default::default(),
            round_badges: None,
            recognizer: Arc::new(Mutex::new(vision::Recognizer::new())),
            resume: ResumeFrame::None,
            resume_note: None,
            cover_samples: Vec::new(),
            cover_candidates: None,
            cover_selection: None,
            latest: None,
            result: None,
            transition: None,
            checking_pixels: false,
            calculating: false,
            pending: String::new(),
            pending_frames: 0,
            published: String::new(),
            round: None,
            pending_round: None,
            round_reads: 0,
            remaining: None,
            started_ms: 0,
            last_frame_ms: 0,
            refresh_deadline_ms: None,
            full_cover_reads: 0,
            seen_opened: false,
            analysis_ms: 0,
            geometry: GeometryState::default(),
            capture: CaptureLifecycle::default(),
            no_frame_error_reported: false,
        }
    }
}
#[derive(Default)]
struct AppState {
    session: Mutex<Session>,
    // Explicit, one-use handoff when replacing the executable mid-round.
    // Ordinary launches never load image history or persist inferred state.
    resume_frame: Mutex<Option<PathBuf>>,
    // If both locks are needed, always acquire session before control. Never
    // call native start/stop/join while either lock is held.
    control: Mutex<Option<ActiveControl>>,
    presentation: Mutex<NativePresentation>,
    previews: Mutex<preview::Frames>,
    quitting: AtomicBool,
    sampling_manual: AtomicBool,
}
#[derive(Default)]
struct NativePresentation {
    overlay: WindowPresentation<OverlayState>,
    refresh: WindowPresentation<RefreshControlState>,
}
struct ActiveControl {
    session_id: u64,
    generation: u64,
    control: Control,
}

#[derive(Clone, Copy, Debug)]
struct CaptureTicket {
    session_id: u64,
    generation: u64,
    hwnd: i64,
    window: WindowGeometry,
}

impl CaptureTicket {
    fn current(self, s: &Session) -> bool {
        capture_current(s, self.session_id, self.generation, self.hwnd)
            && s.capture.window == Some(self.window)
    }

    fn can_install(self, s: &Session, occupied: bool) -> bool {
        self.current(s) && !occupied
    }

    fn owns_retired_control(self, session_id: u64, generation: u64) -> bool {
        session_id == self.session_id && generation < self.generation
    }
}

fn capture_current(s: &Session, id: u64, generation: u64, hwnd: i64) -> bool {
    s.id == id && s.hwnd == hwnd && hwnd != 0
        && s.capture.generation == generation && !s.capture.failed
}

fn observe_capture_window(s: &mut Session, window: WindowGeometry, now: u64) -> bool {
    let retired = s.capture.observe_window(window, now);
    s.geometry.observe_window(window) || retired
}

fn observe_capture_frame(s: &mut Session, width: u32, height: u32, now: u64) -> bool {
    if s.geometry.frame_size.is_some_and(|size| size != (width, height)) {
        // A surface-size change may precede the DWM metadata notification.
        s.capture.retire(now);
        s.geometry.reset_frames();
        true
    } else {
        s.geometry.observe_frame(width, height)
    }
}

fn release_capture_worker(s: &mut Session, ticket: CaptureTicket) {
    if s.id == ticket.session_id && s.hwnd == ticket.hwnd {
        s.capture.release(ticket.generation);
    }
}

#[derive(Serialize)]
struct WindowChoice {
    hwnd: i64,
    title: String,
}

fn foreground(hwnd: i64) -> bool {
    unsafe {
        IsWindow(Some(HWND(hwnd as *mut _))).as_bool()
            && !IsIconic(HWND(hwnd as *mut _)).as_bool()
            && GetForegroundWindow().0 as i64 == hwnd
    }
}
fn frame_bounds(hwnd: i64) -> RECT {
    unsafe {
        let mut r = RECT::default();
        if DwmGetWindowAttribute(
            HWND(hwnd as *mut _),
            DWMWA_EXTENDED_FRAME_BOUNDS,
            &mut r as *mut _ as _,
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
        {
            let _ = GetWindowRect(HWND(hwnd as *mut _), &mut r);
        }
        r
    }
}
fn window_geometry(hwnd: i64) -> WindowGeometry {
    let bounds = frame_bounds(hwnd);
    WindowGeometry {
        width: bounds.right - bounds.left,
        height: bounds.bottom - bounds.top,
        dpi: unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) },
    }
}
fn geometry_current(s: &Session) -> bool {
    !s.capture.pending && !s.capture.failed && s.capture.rebuilding.is_none()
        && s.geometry.ready() && s.geometry.window == Some(window_geometry(s.hwnd))
}
fn window_minimized(hwnd: i64) -> bool {
    unsafe { IsIconic(HWND(hwnd as *mut _)).as_bool() }
}
fn hide_window(app: &tauri::AppHandle, label: &str) {
    let state = app.state::<AppState>();
    let mut presentation = state.presentation.lock().unwrap();
    let visible = match label {
        "overlay" => &mut presentation.overlay.visible,
        "refresh" => &mut presentation.refresh.visible,
        _ => return,
    };
    if *visible == Some(false) { return; }
    if let Some(w) = app.get_webview_window(label) {
        if let Ok(hwnd) = w.hwnd() {
            unsafe {
                let _ = ShowWindow(HWND(hwnd.0), SW_HIDE);
            }
            *visible = Some(false);
        }
    }
}
fn hide_overlay(app: &tauri::AppHandle) {
    // Keep the source discoverable when OBS takes focus. Clear the actual
    // pixels so Window Capture cannot freeze the last recommendation.
    let state = app.state::<AppState>();
    let mut presentation = state.presentation.lock().unwrap();
    let Some(last) = presentation.overlay.payload.as_mut() else { return };
    if !last.visible { return; }
    last.visible = false;
    if app.emit_to("overlay", "overlay-state", &*last).is_err() {
        presentation.overlay.payload = None;
        drop(presentation);
        hide_window(app, "overlay");
    }
}
fn refresh_control_state(s: &Session) -> RefreshControlState {
    let refreshing = s.refresh_deadline_ms.is_some() || s.calculating;
    let attention = !refreshing
        && s.latest
            .as_ref()
            .is_some_and(|c| matches!(c.status.as_str(), "error" | "uncertain" | "waiting_item"));
    RefreshControlState {
        session_id: s.id,
        round_epoch: s.round_epoch,
        revision: s.revision,
        refreshing,
        enabled: s.hwnd != 0 && s.profile.update_mode == UpdateMode::Manual && !refreshing,
        attention,
        message: if refreshing {
            "正在刷新棋盘概率".into()
        } else if attention {
            format!("{}；点击重新识别", s.latest.as_ref().unwrap().message)
        } else if !s.confirmed {
            "刷新棋盘并读取本轮物品".into()
        } else {
            "刷新棋盘概率（不翻格、不换轮）".into()
        },
    }
}
fn refresh_button_offset(
    width: i32,
    height: i32,
    board: Option<Rect>,
    side: i32,
    gap: i32,
) -> (i32, i32) {
    // Place beside the grid, away from the game's own change-round button.
    // A first manual capture has no pixel-derived board yet, so use an
    // in-window fallback until the user explicitly requests that first frame.
    let left = board.map_or(0.473, |r| r.x);
    let top = board.map_or(0.303, |r| r.y);
    (
        ((width as f64 * left).round() as i32 - side - gap).clamp(0, (width - side).max(0)),
        (height as f64 * top)
            .round()
            .clamp(0.0, (height - side).max(0) as f64) as i32,
    )
}
fn present_refresh_control(app: &tauri::AppHandle, s: &Session) {
    let Some(w) = app.get_webview_window("refresh") else {
        return;
    };
    if !s.visible || s.profile.update_mode != UpdateMode::Manual || !foreground(s.hwnd) {
        hide_window(app, "refresh");
        return;
    }
    let bounds = frame_bounds(s.hwnd);
    let width = bounds.right - bounds.left;
    let height = bounds.bottom - bounds.top;
    let scale = w.scale_factor().unwrap_or(1.0);
    let side = (40.0 * scale).round() as i32;
    if width < side || height < side {
        hide_window(app, "refresh");
        return;
    }
    let board = s.latest.as_ref().and_then(|c| c.board);
    let (x, y) = refresh_button_offset(width, height, board, side, (10.0 * scale).round() as i32);
    let position = (bounds.left + x, bounds.top + y);
    let size = (side as u32, side as u32);
    let payload = refresh_control_state(s);
    let state = app.state::<AppState>();
    let mut presentation = state.presentation.lock().unwrap();
    let previous = &mut presentation.refresh;
    if previous.position_changed(position)
        && w.set_position(PhysicalPosition::new(position.0, position.1)).is_ok() {
        previous.position = Some(position);
    }
    if previous.size_changed(size) && w.set_size(tauri::LogicalSize::new(40.0, 40.0)).is_ok() {
        previous.size = Some(size);
    }
    if previous.payload_changed(&payload) && app.emit_to("refresh", "refresh-state", &payload).is_ok() {
        previous.payload = Some(payload);
    }
    if previous.visibility_changed(true) {
        if let Ok(hwnd) = w.hwnd() {
            unsafe {
                let _ = ShowWindow(HWND(hwnd.0), SW_SHOWNOACTIVATE);
            }
            previous.visible = Some(true);
        }
    }
}
fn refresh_overlay(app: &tauri::AppHandle) {
    let handle = app.clone();
    let _ = app.run_on_main_thread(move || present_overlay(&handle));
}
fn overlay_payload(s: &Session) -> Option<OverlayState> {
    let snap = s.latest.as_ref()?;
    if s.result.is_none() {
        if let Some(buffer) = &s.transition {
            if let Some(presentation) = buffer.display(s, snap, now_ms()) {
                return Some(presentation);
            }
        }
    }
    if (snap.session_id, snap.round_epoch, snap.revision) != (s.id, s.round_epoch, s.revision)
        || snap.board.is_none() || s.pending_round.is_some()
        || !matches!(snap.status.as_str(), "ready" | "uncertain" | "waiting_item" | "error")
    {
        return None;
    }
    let solved = s.result.as_ref().filter(|r| {
        r.session_id == s.id && r.round_epoch == s.round_epoch && r.revision == s.revision
            && snap.can_solve() && (r.precision == "reference") == snap.provisional()
    });
    let mut payload = OverlayState {
        client_board: None,
        session_id: s.id,
        round_epoch: s.round_epoch,
        revision: s.revision,
        review: snap.review.clone(),
        probabilities: Vec::new(),
        cells: snap.cells.clone(),
        precision: String::new(),
        message: String::new(),
        visible: true,
        inferred_placements: snap.drawing_placements().to_vec(),
        emphasize_best: false,
    };
    if let Some(result) = solved {
        payload.cells = result.cells.clone();
        payload.probabilities = result.probabilities.clone();
        payload.precision = result.precision.clone();
        payload.inferred_placements = result.inferred_placements.clone();
        payload.emphasize_best = result.emphasize_best;
        payload.message = result.message.clone();
    } else if let Some(review) = &snap.review {
        payload.cells = review.cells.clone();
        payload.message = "模型预览".into();
    } else if snap.status == "ready" && !snap.partial_placements.is_empty() {
        payload.message = "已定位物品占格".into();
    } else {
        return None;
    }
    if s.profile.update_mode == UpdateMode::Manual {
        payload.message = format!("手动快照 · {}", payload.message);
    }
    Some(payload)
}
fn present_overlay(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    // Window calls run on the UI thread while the session remains locked. This
    // serializes validation + show with a capture invalidating that version.
    let guard = state.session.lock().unwrap();
    // This small interactive window remains available even when recognition
    // fails. The probability window itself stays entirely click-through.
    present_refresh_control(app, &guard);
    let s = &*guard;
    let valid = s.visible
        && !s.paused
        && !s.checking_pixels
        && geometry_current(s)
        && foreground(s.hwnd);
    if !valid {
        hide_overlay(app);
        return;
    }
    let (Some(mut payload), Some(snap), Some(w)) = (
        overlay_payload(s),
        s.latest.as_ref(),
        app.get_webview_window("overlay"),
    ) else {
        hide_overlay(app);
        return;
    };
    let Some(board) = snap.board else {
        hide_overlay(app);
        return;
    };
    let Some(canvas) = obs_capture::canvas(s.hwnd, board) else {
        hide_overlay(app);
        return;
    };
    let (position, size) = (canvas.position, canvas.size);
    payload.client_board = Some(canvas.board);
    let mut presentation = state.presentation.lock().unwrap();
    let previous = &mut presentation.overlay;
    if previous.position_changed(position)
        && w.set_position(PhysicalPosition::new(position.0, position.1))
            .is_ok()
    {
        previous.position = Some(position);
    }
    if previous.size_changed(size) && w.set_size(PhysicalSize::new(size.0, size.1)).is_ok() {
        previous.size = Some(size);
    }
    if previous.payload_changed(&payload)
        && app.emit_to("overlay", "overlay-state", &payload).is_ok()
    {
        previous.payload = Some(payload);
    }
    // Tao's normal show() uses SW_SHOW after its initial window creation and
    // can steal focus even though the overlay has WS_EX_NOACTIVATE.
    if previous.visibility_changed(true) {
        if let Ok(hwnd) = w.hwnd() {
            unsafe {
                let _ = ShowWindow(HWND(hwnd.0), SW_SHOWNOACTIVATE);
            }
            previous.visible = Some(true);
        }
    }
}
fn invalidate(s: &mut Session) {
    s.transition = None;
    s.result = None;
    s.checking_pixels = false;
    s.calculating = false;
    s.pending.clear();
    s.pending_frames = 0;
    s.published.clear();
    s.revision += 1;
}
fn changed_snapshot(s: &mut Session, status: &str, message: &str) -> CaptureState {
    invalidate(s);
    s.refresh_deadline_ms = None;
    let mut snapshot = s.latest.clone().unwrap_or_else(|| CaptureState {
        recovery: Default::default(),
        review: None,
        session_id: s.id,
        round_epoch: s.round_epoch,
        revision: s.revision,
        status: String::new(),
        message: String::new(),
        frame_url: String::new(),
        width: 0,
        height: 0,
        content_rect_px: None,
        board: None,
        cells: vec!["uncertain".into(); 45],
        items: s.items.clone(),
        remaining: None,
        round: None,
        confirmed: s.confirmed,
        update_mode: s.profile.update_mode,
        refreshing: false,
        captured_at_ms: None,
        completed_objects: vec![],
        candidate_constraints: vec![],
        partial_placements: vec![],
        reference_ready: [false; 3],
        card_fingerprints: [None, None, None],
        finish: [false; 3],
    });
    snapshot.revision = s.revision;
    snapshot.recovery = s.recovery.view();
    snapshot.review = None;
    snapshot.round_epoch = s.round_epoch;
    snapshot.status = status.into();
    snapshot.partial_placements.clear();
    snapshot.message = message.into();
    // A retry can clone a geometry-only snapshot while the old round is
    // deliberately still recoverable. Its inventory isn't a current reading.
    if snapshot.board.is_some() {
        snapshot.items = s.items.clone();
        snapshot.confirmed = s.confirmed;
    } else {
        snapshot.items = unread_items();
        snapshot.confirmed = false;
    }
    snapshot.update_mode = s.profile.update_mode;
    snapshot.refreshing = false;
    s.latest = Some(snapshot.clone());
    snapshot
}
fn geometry_changed(s: &mut Session) -> CaptureState {
    s.activity.interrupt();
    s.cover_candidates = None;
    s.resume.interrupt_confirmation();
    // Resizing cancels results, not a user-requested refresh or this game round.
    let deadline = s.refresh_deadline_ms.or_else(|| {
        (s.profile.update_mode == UpdateMode::Manual && s.calculating)
            .then_some(s.started_ms + 15000)
    });
    let idle_manual = s.profile.update_mode == UpdateMode::Manual && deadline.is_none();
    let (status, message) = if s.paused {
        ("paused", "已暂停；继续后重新定位游戏区域")
    } else if idle_manual {
        ("manual", "窗口大小已变化，请点击刷新重新定位")
    } else {
        ("searching", "窗口或游戏区域变化，等待画面稳定")
    };
    unlocated_snapshot(s, status, message, deadline)
}

fn unlocated_snapshot(s: &mut Session, status: &str, message: &str, deadline: Option<u64>) -> CaptureState {
    let mut snapshot = changed_snapshot(s, status, message);
    s.refresh_deadline_ms = deadline;
    snapshot.refreshing = deadline.is_some();
    snapshot.items = unread_items();
    snapshot.round = None;
    snapshot.reference_ready = [false; 3];
    snapshot.finish = [false; 3];
    snapshot.card_fingerprints = Default::default();
    snapshot.board = None;
    snapshot.content_rect_px = None;
    snapshot.cells = vec!["uncertain".into(); 45];
    snapshot.remaining = None;
    snapshot.confirmed = false;
    snapshot.completed_objects.clear();
    snapshot.candidate_constraints.clear();
    snapshot.partial_placements.clear();
    snapshot.frame_url.clear();
    snapshot.captured_at_ms = None;
    s.latest = Some(snapshot.clone());
    snapshot
}
fn settings_changed(s: &mut Session) -> CaptureState {
    s.resume.interrupt_confirmation();
    if s.profile.update_mode == UpdateMode::Manual {
        changed_snapshot(s, "manual", "设置已保存，点击刷新读取棋盘")
    } else {
        changed_snapshot(s, "searching", "等待棋盘更新")
    }
}
fn frame_requested(s: &Session) -> bool {
    s.cover_selection.is_none()
        && (s.profile.update_mode == UpdateMode::Auto || s.refresh_deadline_ms.is_some())
}
fn begin_manual_refresh(s: &mut Session, now: u64) -> Result<CaptureState, String> {
    if s.cover_selection.is_some() { return Err("正在选择未翻开样本".into()); }
    if s.profile.update_mode != UpdateMode::Manual {
        return Err("请先切换到手动模式".into());
    }
    if refresh_control_state(s).refreshing {
        return Err("正在刷新，请等待本次完成".into());
    }
    s.paused = false;
    s.activity.interrupt();
    s.resume.interrupt_confirmation();
    s.started_ms = now;
    let previous = overlay_transition::Transition::from_result(s, now);
    let mut snapshot = changed_snapshot(s, "searching", "正在读取当前棋盘");
    s.transition = previous;
    s.refresh_deadline_ms = Some(now + 15000);
    snapshot.refreshing = true;
    s.latest = Some(snapshot.clone());
    Ok(snapshot)
}
fn expire_manual_refresh(s: &mut Session, now: u64) -> Option<CaptureState> {
    if s.refresh_deadline_ms
            .is_some_and(|deadline| now >= deadline)
    {
        Some(changed_snapshot(
            s,
            "error",
            "刷新超时，请恢复游戏窗口后重试",
        ))
    } else {
        None
    }
}
fn missing_frame_snapshot(s: &mut Session, now: u64) -> Option<CaptureState> {
    if s.no_frame_error_reported
        || now.saturating_sub(s.last_frame_ms) <= 5000
        || s.latest
            .as_ref()
            .is_some_and(|c| c.captured_at_ms.is_some())
    {
        return None;
    }
    s.no_frame_error_reported = true;
    invalidate(s);
    let snap = CaptureState {
        recovery: s.recovery.view(),
        review: None,
        session_id: s.id,
        round_epoch: s.round_epoch,
        revision: s.revision,
        status: "error".into(),
        message: "捕获尚未返回画面，请切回游戏或重新连接".into(),
        frame_url: String::new(),
        width: 0,
        height: 0,
        content_rect_px: None,
        board: None,
        cells: vec!["uncertain".into(); 45],
        items: s.items.clone(),
        remaining: None,
        round: None,
        confirmed: false,
        update_mode: s.profile.update_mode,
        refreshing: false,
        captured_at_ms: None,
        completed_objects: vec![],
        candidate_constraints: vec![],
        partial_placements: vec![],
        reference_ready: [false; 3],
        card_fingerprints: [None, None, None],
        finish: [false; 3],
    };
    s.latest = Some(snap.clone());
    Some(snap)
}
fn save_profile(app: &tauri::AppHandle, profile: &Profile) {
    if let Ok(dir) = app.path().app_data_dir() {
        let _ = std::fs::create_dir_all(&dir);
        if let Ok(data) = serde_json::to_vec_pretty(profile) {
            let _ = std::fs::write(dir.join("profile.json"), data);
        }
    }
}
fn saved_profile(app: &tauri::AppHandle) -> Profile {
    app.path()
        .app_data_dir()
        .ok()
        .and_then(|p| std::fs::read(p.join("profile.json")).ok())
        .and_then(|b| serde_json::from_slice::<Profile>(&b).ok())
        .filter(|p| p.board.is_none_or(valid_rect))
        .unwrap_or_else(|| Profile {
            update_mode: UpdateMode::Auto,
            ..Profile::default()
        })
}

#[derive(Clone)]
struct CoverCandidates {
    token: u64,
    session_id: u64,
    generation: u64,
    round_epoch: u64,
    samples: Vec<CoverSample>,
}
#[derive(Serialize)]
struct CoverSelection {
    token: u64,
    images: Vec<String>,
}
#[derive(Serialize)]
struct CoverReferenceInfo {
    count: usize,
    images: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}
fn cover_reference_path(app: &tauri::AppHandle) -> Result<std::path::PathBuf, String> {
    app.path().app_data_dir().map(|dir| dir.join("cover-reference.json"))
        .map_err(|_| "未翻开样本文件无法读取，请清除或重新选择".into())
}
fn cover_images(samples: &[CoverSample]) -> Result<Vec<String>, String> {
    use image::ImageEncoder;
    samples
        .iter()
        .map(|sample| {
            if !sample.valid() {
                return Err("未翻开样本文件无法读取，请清除或重新选择".into());
            }
            let rgb: Vec<u8> = sample.rgb.iter().flatten().copied().collect();
            let mut bytes = Vec::new();
            image::codecs::png::PngEncoder::new(&mut bytes)
                .write_image(
                    &rgb,
                    SAMPLE_SIZE as u32,
                    SAMPLE_SIZE as u32,
                    image::ExtendedColorType::Rgb8,
                )
                .map_err(|_| "未翻开样本文件无法读取，请清除或重新选择".to_owned())?;
            Ok(format!(
                "data:image/png;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            ))
        })
        .collect()
}
fn cover_info(samples: &[CoverSample]) -> Result<CoverReferenceInfo, String> {
    Ok(CoverReferenceInfo {
        count: samples.len(),
        images: cover_images(samples)?,
        error: None,
    })
}
#[tauri::command]
fn get_cover_reference(app: tauri::AppHandle) -> CoverReferenceInfo {
    let result = cover_reference_path(&app)
        .and_then(|path| cover_reference::load(&path))
        .and_then(|samples| cover_info(&samples));
    result.unwrap_or_else(|error| CoverReferenceInfo {
        count: 0,
        images: Vec::new(),
        error: Some(error),
    })
}
fn freeze_cover_selection(s: &mut Session) -> Result<CoverSelection, String> {
    let candidate = s
        .cover_candidates
        .as_ref()
        .filter(|c| {
            s.hwnd != 0
                && c.session_id == s.id
                && c.generation == s.capture.generation
                && c.round_epoch == s.round_epoch
        })
        .ok_or("请先刷新游戏画面，再选择未翻开样本")?
        .clone();
    let response = CoverSelection {
        token: candidate.token,
        images: cover_images(&candidate.samples)?,
    };
    s.cover_selection = Some(candidate);
    Ok(response)
}
#[tauri::command]
fn begin_cover_selection(
    app: tauri::AppHandle,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
) -> Result<CoverSelection, String> {
    let state = app.state::<AppState>();
    let (selection, snapshot) = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        let selection = freeze_cover_selection(&mut s)?;
        let snapshot = changed_snapshot(&mut s, "manual", "正在选择未翻开样本");
        (selection, snapshot)
    };
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    refresh_overlay(&app);
    Ok(selection)
}
fn selected_cover_samples(
    s: &Session,
    token: u64,
    indices: &[usize],
) -> Result<Vec<CoverSample>, String> {
    // Frozen appearance samples remain valid if capture restarts after a resize.
    // They no longer depend on the current frame's geometry or generation.
    let candidate = s
        .cover_selection
        .as_ref()
        .filter(|c| {
            c.token == token
                && c.session_id == s.id
                && c.round_epoch == s.round_epoch
                && s.hwnd != 0
        })
        .ok_or("样本选择已失效，请重新选择")?;
    if indices.is_empty() {
        return Err("请选择至少一个未翻开的格子".into());
    }
    let mut unique = indices.to_vec();
    unique.sort_unstable();
    unique.dedup();
    unique
        .into_iter()
        .map(|index| {
            candidate
                .samples
                .get(index)
                .cloned()
                .ok_or_else(|| "样本选择已失效，请重新选择".to_owned())
        })
        .collect()
}
fn replace_cover_samples(s: &mut Session, samples: Vec<CoverSample>) {
    s.recognizer = Arc::new(Mutex::new(vision::Recognizer::with_cover_samples(&samples)));
    s.resume = ResumeFrame::None;
    s.resume_note = None;
    s.cover_samples = samples;
    s.cover_selection = None;
    s.cover_candidates = None;
}
fn cover_selection_finished(s: &mut Session, message: &str) -> CaptureState {
    let status = if s.paused { "paused" } else if s.profile.update_mode == UpdateMode::Manual { "manual" } else { "searching" };
    changed_snapshot(s, status, message)
}
#[tauri::command]
fn save_cover_selection(
    app: tauri::AppHandle,
    token: u64,
    indices: Vec<usize>,
) -> Result<CoverReferenceInfo, String> {
    let state = app.state::<AppState>();
    let (info, snapshot) = {
        let mut s = state.session.lock().unwrap();
        let samples = selected_cover_samples(&s, token, &indices)?;
        let info = cover_info(&samples)?;
        // Commit to disk before changing active references. A failed save
        // leaves both the old reference and the frozen selection available.
        cover_reference::save(&cover_reference_path(&app)?, &samples)?;
        replace_cover_samples(&mut s, samples);
        let snapshot = cover_selection_finished(&mut s, "未翻开样本已保存，请刷新棋盘");
        (info, snapshot)
    };
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    refresh_overlay(&app);
    Ok(info)
}
#[tauri::command]
fn cancel_cover_selection(app: tauri::AppHandle, token: u64) -> Result<(), String> {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        if s.cover_selection.is_none() { return Ok(()); }
        if s.cover_selection.as_ref().is_some_and(|c| c.token != token) {
            return Err("样本选择已失效，请重新选择".into());
        }
        s.cover_selection = None;
        cover_selection_finished(&mut s, "已取消样本选择，请刷新棋盘")
    };
    let _ = app.emit_to("main", "capture-state", snapshot);
    refresh_overlay(&app);
    Ok(())
}
#[tauri::command]
fn clear_cover_reference(app: tauri::AppHandle) -> Result<CoverReferenceInfo, String> {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        cover_reference::save(&cover_reference_path(&app)?, &[])?;
        replace_cover_samples(&mut s, Vec::new());
        if s.hwnd != 0 {
            Some(cover_selection_finished(
                &mut s,
                "已清除固定样本，请刷新棋盘",
            ))
        } else {
            None
        }
    };
    hide_overlay(&app);
    if let Some(snapshot) = snapshot {
        let _ = app.emit_to("main", "capture-state", snapshot);
    }
    refresh_overlay(&app);
    cover_info(&[])
}
fn item_fits_board(width: u32, height: u32) -> bool {
    width > 0 && height > 0
        && ((width <= vision::COLS as u32 && height <= vision::ROWS as u32)
            || (height <= vision::COLS as u32 && width <= vision::ROWS as u32))
}
fn valid_items(items: &[ItemSpec]) -> bool {
    items.len() == 3
        && items
            .iter()
            .all(|i| item_fits_board(i.width, i.height) && (0..=7).contains(&i.remaining_count))
        && items
            .iter()
            .map(|i| i.width * i.height * i.remaining_count as u32)
            .sum::<u32>()
            <= (vision::COLS * vision::ROWS) as u32
}
// All covers must be accounted for before treating unresolved pixels as an
// opened region awaiting completion. This never invents an item's identity.
fn awaiting_item_completion(cells: &[String], remaining: Option<u32>) -> bool {
    cells.len() == vision::COLS * vision::ROWS
        && remaining.is_some_and(|n| {
            n as usize
                == cells
                    .iter()
                    .filter(|cell| cell.as_str() == "unknown")
                    .count()
        })
        && cells
            .iter()
            .any(|cell| matches!(cell.as_str(), "item0" | "item1" | "item2" | "uncertain"))
}

/// A solver/display projection only. Captured cells and HUD inventory stay intact.
fn project_partial_board(
    cells: &[String],
    items: &[ItemSpec],
    placements: &[InferredPlacement],
) -> Option<(Vec<String>, Vec<ItemSpec>)> {
    if cells.len() != 45 || !valid_items(items) {
        return None;
    }
    let mut projected = cells.to_vec();
    let mut inventory = items.to_vec();
    let mut occupied = [false; 45];
    let mut seen: Vec<&InferredPlacement> = Vec::new();
    for p in placements {
        if seen.contains(&p) {
            continue;
        }
        let item = inventory.get_mut(p.item_index)?;
        if p.width == 0
            || p.height == 0
            || p.x >= 9
            || p.y >= 5
            || p.width > 9 - p.x
            || p.height > 5 - p.y
            || !((p.width == item.width as usize && p.height == item.height as usize)
                || (p.width == item.height as usize && p.height == item.width as usize))
            || item.remaining_count <= 0
        {
            return None;
        }
        let label = format!("item{}", p.item_index);
        let mut observed_fragment = false;
        for y in p.y..p.y + p.height {
            for x in p.x..p.x + p.width {
                let index = y * 9 + x;
                let cell = cells[index].as_str();
                if occupied[index] || !(cell == "unknown" || cell == "uncertain" || cell == label) {
                    return None;
                }
                observed_fragment |= cell != "unknown";
                occupied[index] = true;
                projected[index] = "completed".into();
            }
        }
        if !observed_fragment {
            return None;
        }
        item.remaining_count -= 1;
        seen.push(p);
    }
    projected
        .iter()
        .all(|c| matches!(c.as_str(), "unknown" | "empty" | "completed"))
        .then_some((projected, inventory))
}
fn item_reading_error(
    items: &[ItemSpec],
    count_errors: Option<&[Option<String>; 3]>,
    mode: UpdateMode,
) -> String {
    if items.len() != 3 {
        return "未读全三张物品卡片，请刷新或校正".into();
    }
    let slots = |matches: fn(&ItemSpec) -> bool| {
        items
            .iter()
            .enumerate()
            .filter(|(_, item)| matches(item))
            .map(|(index, _)| (index + 1).to_string())
            .collect::<Vec<_>>()
            .join("、")
    };
    let mut errors = Vec::new();
    let sizes = slots(|i| i.width == 0 || i.height == 0);
    if !sizes.is_empty() {
        errors.push(format!("未读到物品 {sizes} 的尺寸"));
    }
    let counts = slots(|i| i.remaining_count < 0);
    if !counts.is_empty() {
        let details = items.iter().enumerate().filter_map(|(index, item)| {
            if item.remaining_count >= 0 { return None; }
            count_errors.and_then(|reasons| reasons.get(index))
                .and_then(Option::as_deref)
                .map(|reason| format!("物品 {} 的数量识别失败：{reason}", index + 1))
        }).collect::<Vec<_>>();
        if details.len() < items.iter().filter(|i| i.remaining_count < 0).count() {
            errors.push(format!("未读到物品 {counts} 的剩余件数"));
        }
        errors.extend(details);
    }
    let large = slots(|i| i.width > 0 && i.height > 0 && !item_fits_board(i.width, i.height));
    if !large.is_empty() {
        errors.push(format!("物品 {large} 的尺寸无法放入 9×5 棋盘（含旋转）"));
    }
    let excess = slots(|i| i.remaining_count > 7);
    if !excess.is_empty() {
        errors.push(format!("物品 {excess} 的剩余件数超出支持范围（0–7 件）"));
    }
    if errors.is_empty() {
        errors.push("物品总占格数超过 45 格".into());
    }
    let advice = if mode == UpdateMode::Auto && (!counts.is_empty() || !sizes.is_empty()) {
        "画面变化后自动重试"
    } else {
        "请刷新或校正"
    };
    format!("{}，{advice}", errors.join("；"))
}
fn valid_rect(r: Rect) -> bool {
    r.array().iter().all(|v| v.is_finite())
        && r.x >= 0.0
        && r.y >= 0.0
        && r.width >= 0.1
        && r.height >= 0.1
        && r.x + r.width <= 1.001
        && r.y + r.height <= 1.001
}
#[tauri::command]
fn list_windows() -> Result<Vec<WindowChoice>, String> {
    Ok(Window::enumerate()
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|w| {
            let title = w.title().ok()?;
            if title.is_empty() || title.starts_with("BA ") {
                None
            } else {
                Some(WindowChoice {
                    hwnd: w.as_raw_hwnd() as i64,
                    title,
                })
            }
        })
        .collect())
}
fn end_capture(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let old = {
        let mut s = state.session.lock().unwrap();
        s.id += 1;
        s.hwnd = 0;
        s.result = None;
        s.resume = ResumeFrame::None;
        s.resume_note = None;
        s.cover_candidates = None;
        s.cover_selection = None;
        state.previews.lock().unwrap().clear();
        // Detach atomically with invalidation; a late worker cannot take the
        // control of a subsequent user connection.
        state.control.lock().unwrap().take()
    };
    hide_overlay(app);
    hide_window(app, "refresh");
    if let Some(old) = old {
        std::thread::spawn(move || { let _ = old.control.stop(); });
    }
}
#[tauri::command]
fn stop_capture(app: tauri::AppHandle) {
    end_capture(&app)
}

fn capture_settings<T>(hwnd: i64, flags: T) -> Settings<T, Window> {
    Settings::new(
        Window::from_raw_hwnd(hwnd as *mut _),
        CursorCaptureSettings::WithoutCursor,
        DrawBorderSettings::Default,
        SecondaryWindowSettings::Default,
        MinimumUpdateIntervalSettings::Default,
        DirtyRegionSettings::Default,
        ColorFormat::Rgba8,
        flags,
    )
}

fn create_native_capture(app: &tauri::AppHandle, ticket: CaptureTicket) -> Result<Control, String> {
    let settings = capture_settings(ticket.hwnd, (app.clone(), ticket.session_id, ticket.generation, ticket.hwnd));
    Capturer::start_free_threaded(settings).map_err(|e| format!("WGC 捕获失败：{e}"))
}

fn install_native_capture(app: &tauri::AppHandle, ticket: CaptureTicket, control: Control) -> bool {
    let state = app.state::<AppState>();
    let mut control = Some(control);
    let mut changed = None;
    let installed = {
        let mut s = state.session.lock().unwrap();
        if ticket.current(&s) && !state.quitting.load(Ordering::Relaxed) {
            if !window_minimized(ticket.hwnd)
                && observe_capture_window(&mut s, window_geometry(ticket.hwnd), now_ms()) {
                changed = Some(geometry_changed(&mut s));
            }
            if ticket.current(&s) {
                let mut slot = state.control.lock().unwrap();
                // No worker may overwrite another installed control, even if
                // a stale startup returns after stop or a newer connection.
                if ticket.can_install(&s, slot.is_some()) && s.capture.installed(ticket.generation) {
                    *slot = Some(ActiveControl {
                        session_id: ticket.session_id,
                        generation: ticket.generation,
                        control: control.take().unwrap(),
                    });
                    s.last_frame_ms = now_ms();
                    s.no_frame_error_reported = false;
                    true
                } else { false }
            } else { false }
        } else { false }
    };
    // Even a rejected start owns live resources. Explicitly stop and join it;
    // dropping CaptureControl alone detaches the native thread.
    if let Some(control) = control {
        if let Err(error) = control.stop() {
            rebuild_failure(app, ticket, error.to_string(), true);
        }
    }
    if let Some(snapshot) = changed { let _ = app.emit_to("main", "capture-state", snapshot); }
    installed
}

#[tauri::command]
fn start_capture(
    app: tauri::AppHandle,
    hwnd: i64,
    refresh_on_connect: Option<bool>,
) -> Result<u64, String> {
    if !unsafe { IsWindow(Some(HWND(hwnd as *mut _))).as_bool() } {
        return Err("目标窗口已关闭，请刷新窗口列表".into());
    }
    let cover_samples = cover_reference::load(&cover_reference_path(&app)?)?;
    let state = app.state::<AppState>();
    let (ticket, old) = {
        let mut s = state.session.lock().unwrap();
        let id = s.id + 1;
        let window = window_geometry(hwnd);
        let old = state.control.lock().unwrap().take();
        *s = Session {
            id,
            hwnd,
            last_frame_ms: now_ms(),
            profile: saved_profile(&app),
            recognizer: Arc::new(Mutex::new(vision::Recognizer::with_cover_samples(
                &cover_samples,
            ))),
            resume: take_launch_resume(&state),
            cover_samples,
            capture: CaptureLifecycle::new(window, now_ms()),
            ..Session::default()
        };
        (
            CaptureTicket {
                session_id: id,
                generation: s.capture.generation,
                hwnd,
                window,
            },
            old,
        )
    };
    refresh_overlay(&app);
    if let Some(old) = old {
        let _ = old.control.stop();
    }
    {
        let mut s = state.session.lock().unwrap();
        if !ticket.current(&s) {
            release_capture_worker(&mut s, ticket);
            return Err("连接请求已取消或窗口尺寸已变化".into());
        }
    }
    let control = create_native_capture(&app, ticket).map_err(|error| {
        let mut s = state.session.lock().unwrap();
        if ticket.current(&s) {
            s.hwnd = 0;
            s.resume = ResumeFrame::None;
        }
        release_capture_worker(&mut s, ticket);
        error
    })?;
    let installed = install_native_capture(&app, ticket, control);
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        release_capture_worker(&mut s, ticket);
        if installed && ticket.current(&s) {
            manual_connection_snapshot(&mut s, refresh_on_connect, now_ms())
        } else {
            None
        }
    };
    if let Some(snapshot) = snapshot {
        let _ = app.emit_to("main", "capture-state", snapshot);
    }
    Ok(ticket.session_id)
}

fn manual_connection_snapshot(
    s: &mut Session,
    refresh_on_connect: Option<bool>,
    now: u64,
) -> Option<CaptureState> {
    if s.profile.update_mode != UpdateMode::Manual {
        return None;
    }
    if refresh_on_connect == Some(true) {
        // A successful connection stays established if another request is
        // already in progress; never replace that request or its deadline.
        begin_manual_refresh(s, now).ok()
    } else {
        Some(changed_snapshot(s, "manual", "点击刷新读取当前棋盘"))
    }
}

fn take_launch_resume(state: &AppState) -> ResumeFrame {
    state.resume_frame.lock().unwrap().take().map_or(ResumeFrame::None, ResumeFrame::File)
}

fn capture_failure(
    s: &mut Session,
    ticket: CaptureTicket,
    error: &str,
    teardown_failed: bool,
) -> Option<CaptureState> {
    if s.id != ticket.session_id || s.hwnd != ticket.hwnd {
        return None;
    }
    if !teardown_failed && !ticket.current(s) {
        release_capture_worker(s, ticket);
        return None;
    }
    if !s.capture.fail(ticket.generation) {
        return None;
    }
    s.resume = ResumeFrame::None;
    // A terminal failure finishes an explicit refresh with this error;
    // successful rebinds never change its original deadline.
    Some(changed_snapshot(
        s,
        "error",
        &format!("重新建立捕获失败，请重新连接：{error}"),
    ))
}

fn rebuild_failure(
    app: &tauri::AppHandle,
    ticket: CaptureTicket,
    error: String,
    teardown_failed: bool,
) {
    let state = app.state::<AppState>();
    let snapshot = capture_failure(
        &mut state.session.lock().unwrap(),
        ticket,
        &error,
        teardown_failed,
    );
    if let Some(snapshot) = snapshot {
        let _ = app.emit_to("main", "capture-state", snapshot);
        refresh_overlay(app);
    }
}

fn rebuild_capture(app: tauri::AppHandle, ticket: CaptureTicket, old: Option<ActiveControl>) {
    // Join the retired callback thread before reusing the shared Recognizer.
    // A version check alone cannot undo mutations by already-running OCR/vision.
    if let Some(old) = old {
        if let Err(error) = old.control.stop() {
            rebuild_failure(&app, ticket, error.to_string(), true);
            return;
        }
    }
    let state = app.state::<AppState>();
    let proceed = {
        let mut s = state.session.lock().unwrap();
        if ticket.current(&s) && !window_minimized(ticket.hwnd)
            && observe_capture_window(&mut s, window_geometry(ticket.hwnd), now_ms()) {
            geometry_changed(&mut s);
        }
        ticket.current(&s) && s.capture.rebuilding == Some(ticket.generation)
            && !window_minimized(ticket.hwnd) && !state.quitting.load(Ordering::Relaxed)
    };
    if proceed {
        match create_native_capture(&app, ticket) {
            Ok(control) => { install_native_capture(&app, ticket, control); }
            Err(error) => {
                rebuild_failure(&app, ticket, error, false);
                return;
            }
        }
    }
    let mut s = state.session.lock().unwrap();
    // Later resizes keep pending=true. Release only after every local native
    // control has been stopped and joined, including a rejected startup.
    release_capture_worker(&mut s, ticket);
}

fn schedule_capture_rebuild(app: &tauri::AppHandle) {
    let state = app.state::<AppState>();
    let work = {
        let mut s = state.session.lock().unwrap();
        if s.hwnd == 0 || window_minimized(s.hwnd) || state.quitting.load(Ordering::Relaxed) {
            return;
        }
        let Some((generation, window)) = s.capture.claim(now_ms()) else {
            return;
        };
        let ticket = CaptureTicket {
            session_id: s.id,
            generation,
            hwnd: s.hwnd,
            window,
        };
        let mut slot = state.control.lock().unwrap();
        // Only detach this connection's retired generation.
        let old = if slot
            .as_ref()
            .is_some_and(|c| ticket.owns_retired_control(c.session_id, c.generation))
        {
            slot.take()
        } else {
            None
        };
        s.geometry.reset_frames();
        (ticket, old)
    };
    let app = app.clone();
    std::thread::spawn(move || rebuild_capture(app, work.0, work.1));
}

#[tauri::command]
fn set_update_mode(
    app: tauri::AppHandle,
    mode: UpdateMode,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let (profile, snapshot) = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        s.profile.update_mode = mode;
        s.paused = false;
        let snapshot = settings_changed(&mut s);
        (s.profile.clone(), snapshot)
    };
    save_profile(&app, &profile);
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    Ok(())
}
#[tauri::command]
fn refresh_capture(
    app: tauri::AppHandle,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        if !unsafe { IsWindow(Some(HWND(s.hwnd as *mut _))).as_bool() }
            || unsafe { IsIconic(HWND(s.hwnd as *mut _)).as_bool() }
        {
            return Err("请先恢复游戏窗口，再点击刷新".into());
        }
        begin_manual_refresh(&mut s, now_ms())?
    };
    let _ = app.emit_to("main", "capture-state", snapshot);
    refresh_overlay(&app);
    Ok(())
}
#[tauri::command]
fn set_paused(app: tauri::AppHandle, paused: bool) {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        s.paused = paused;
        if paused {
            changed_snapshot(&mut s, "paused", "已暂停")
        } else {
            settings_changed(&mut s)
        }
    };
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
}
#[tauri::command]
fn set_overlay_visible(app: tauri::AppHandle, visible: bool) {
    app.state::<AppState>().session.lock().unwrap().visible = visible;
    refresh_overlay(&app)
}
#[tauri::command]
fn clear_overlay(app: tauri::AppHandle) {
    {
        let state = app.state::<AppState>();
        let mut s = state.session.lock().unwrap();
        s.result = None;
        s.transition = None;
        s.calculating = false;
    }
    hide_overlay(&app);
    refresh_overlay(&app);
}
#[tauri::command]
fn solver_started(
    app: tauri::AppHandle,
    session_id: u64,
    round_epoch: u64,
    revision: u64,
) -> Result<(), String> {
    {
        let state = app.state::<AppState>();
        let mut s = state.session.lock().unwrap();
        require_version(&s, session_id, round_epoch, revision)?;
        if s.latest.as_ref().is_none_or(|c| !c.can_solve()) {
            return Err("棋盘尚未就绪".into());
        }
        s.calculating = true;
    }
    refresh_overlay(&app);
    Ok(())
}
#[tauri::command]
fn calibrate(
    app: tauri::AppHandle,
    rect: Rect,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
) -> Result<(), String> {
    if rect.array().iter().any(|v| !v.is_finite())
        || rect.x < 0.0
        || rect.y < 0.0
        || rect.width < 0.1
        || rect.height < 0.1
        || rect.x + rect.width > 1.001
        || rect.y + rect.height > 1.001
    {
        return Err("请在画面内框选完整棋盘".into());
    }
    let state = app.state::<AppState>();
    let (profile, snapshot) = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        let snap = s.latest.as_ref().ok_or("尚无捕获画面")?;
        if snap.width == 0 || snap.height == 0 {
            return Err("请先刷新取得画面，再框选棋盘".into());
        }
        let content = snap
            .content_rect_px
            .ok_or("尚未定位游戏内容区，请恢复清晰画面后刷新")?;
        // Keep existing 16:9 profiles in the board's center-anchored canvas.
        let [x, y, w, h] = vision::layout_region(content, vision::LayoutAnchor::Center);
        let r = Rect {
            x: (rect.x * snap.width as f64 - x) / w,
            y: (rect.y * snap.height as f64 - y) / h,
            width: rect.width * snap.width as f64 / w,
            height: rect.height * snap.height as f64 / h,
        };
        if r.x < 0.0 || r.y < 0.0 || r.x + r.width > 1.01 || r.y + r.height > 1.01 {
            return Err("棋盘必须位于游戏内容区域内".into());
        }
        s.profile.board = Some(r);
        s.recognizer = Arc::new(Mutex::new(vision::Recognizer::with_cover_samples(
            &s.cover_samples,
        )));
        s.cover_candidates = None;
        s.cover_selection = None;
        let snapshot = settings_changed(&mut s);
        (s.profile.clone(), snapshot)
    };
    save_profile(&app, &profile);
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    Ok(())
}
#[tauri::command]
fn confirm_items(
    app: tauri::AppHandle,
    items: Vec<ItemSpec>,
    expected_session: u64,
    expected_round_epoch: u64,
    expected_revision: u64,
) -> Result<(), String> {
    if !valid_items(&items) {
        return Err(
            "需要三类物品：尺寸为正整数且旋转后能放入9×5棋盘、剩余件数0–7，剩余面积合计不超过45格"
                .into(),
        );
    }
    let state = app.state::<AppState>();
    let (profile, snapshot) = {
        let mut s = state.session.lock().unwrap();
        require_version(
            &s,
            expected_session,
            expected_round_epoch,
            expected_revision,
        )?;
        recovery::edit_cards(&mut s, &items);
        s.items = items;
        s.confirmed = true;
        let snapshot = recovery::request(&mut s);
        (s.profile.clone(), snapshot)
    };
    save_profile(&app, &profile);
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    Ok(())
}
fn clear_round(s: &mut Session) {
    s.activity = Default::default();
    s.recovery = Default::default();
    s.round_epoch += 1;
    s.recognizer = Arc::new(Mutex::new(vision::Recognizer::with_cover_samples(
        &s.cover_samples,
    )));
    s.resume = ResumeFrame::None;
    s.resume_note = None;
    s.cover_candidates = None;
    s.cover_selection = None;
    s.items = unread_items();
    s.round_badges = None;
    s.confirmed = false;
    s.remaining = None;
    s.seen_opened = false;
    s.full_cover_reads = 0;
    s.latest = None;
    invalidate(s);
}
fn observe_round(s: &mut Session, round: Option<String>) {
    let Some(round) = round else {
        s.pending_round = None;
        s.round_reads = 0;
        return;
    };
    if s.round.is_none() {
        s.round = Some(round);
    } else if s.round.as_ref() != Some(&round) {
        if s.pending_round.as_ref() == Some(&round) {
            s.round_reads += 1;
        } else {
            s.pending_round = Some(round.clone());
            s.round_reads = 1;
        }
        if s.round_reads >= 2 {
            clear_round(s);
            s.round = Some(round);
            s.pending_round = None;
            s.round_reads = 0;
        }
    } else {
        s.pending_round = None;
        s.round_reads = 0;
    }
}
fn observe_full_cover(s: &mut Session, all_covered: bool) -> bool {
    if all_covered && s.seen_opened {
        s.full_cover_reads += 1;
    } else {
        s.full_cover_reads = 0;
    }
    if s.full_cover_reads >= 2 {
        clear_round(s);
        true
    } else {
        false
    }
}
fn full_cover_observed(analysis: &vision::Analysis, remaining: Option<u32>) -> bool {
    remaining == Some(45)
        && analysis.finish.iter().all(|f| !f)
        && (analysis.fresh_initial_grid
            || (analysis.present && analysis.cells.iter().all(|c| c == "unknown")))
}
// Both live capture and same-round image replay must pass the same stability,
// observed-cell count, inventory and partial-placement checks before solving.
fn assess_observation(
    s: &mut Session,
    analysis: &vision::Analysis,
    hud: &ocr::Hud,
    partial_placements: &[InferredPlacement],
    partial_resolved: bool,
    review: Option<&BoardReview>,
    (width, height): (u32, u32),
    observed_ms: u64,
) -> (&'static str, String) {
    let manual = s.profile.update_mode == UpdateMode::Manual || s.refresh_deadline_ms.is_some();
    if analysis.present && hud.remaining.is_some_and(|n| n < 45) {
        s.seen_opened = true;
    }
    // Confirm the actual proposed rectangles as well as raw observations.
    // A first-frame preview never counts as its own second observation.
    let candidate = format!(
        "{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{:?}|{partial_resolved}|{width}x{height}|{:?}|{:?}|{:?}|{:?}|{}|{review:?}",
        analysis.cells,
        s.items,
        hud.remaining,
        hud.round,
        analysis.completed_objects,
        analysis.candidate_constraints,
        partial_placements,
        analysis.board,
        analysis.card_fingerprints,
        analysis.finish,
        hud.counts,
        analysis.present
    );
    if s.pending != candidate {
        s.pending = candidate;
        s.pending_frames = 1;
        if !manual {
            s.started_ms = observed_ms;
        }
    } else {
        s.pending_frames = s.pending_frames.saturating_add(1);
    }
    let opened = analysis
        .cells
        .iter()
        .filter(|c| c.as_str() != "unknown")
        .count() as u32;
    let (mut status, mut message) = if !analysis.present {
        ("uncertain", analysis.message.clone())
    } else if !s.confirmed {
        (
            "uncertain",
            item_reading_error(&s.items, Some(&hud.count_errors), s.profile.update_mode),
        )
    } else if s.pending_round.is_some() {
        ("uncertain", "正在确认轮次，暂停推荐".into())
    } else if hud.remaining.is_none() {
        ("uncertain", "未读到剩余格数，等待清晰画面".into())
    } else if analysis
            .finish
            .iter()
            .zip(hud.counts)
            .enumerate().any(|(i, (&finished, count))| finished && count.is_some_and(|n| n > 0) && !s.recovery.count_edited(i))
    {
        ("uncertain", "物品完成标记与数量不一致，等待画面稳定".into())
    } else if !partial_resolved
        && awaiting_item_completion(&analysis.cells, hud.remaining)
    {
        (
            "waiting_item",
            if manual {
                "物品位置待确认，已暂停推荐。画面变化后点击刷新".into()
            } else {
                "物品位置待确认，已暂停推荐。画面变化后自动重试".into()
            },
        )
    } else if !partial_resolved {
        (
            "uncertain",
            if analysis.manual_cover_mismatch {
                "未翻开样本不匹配，请检查画面或更新样本".into()
            } else {
                "有格子待确认，请在预览中校正".into()
            },
        )
    } else if opened != 45 - hud.remaining.unwrap() {
        ("uncertain", "翻格数量与画面尚未一致".into())
    } else if s.remaining.is_some_and(|n| hud.remaining.unwrap() > n)
        && !(s.recovery.check_count && s.pending_frames >= 2 && hud.round.is_some() && hud.round == s.round)
    {
        ("uncertain", "剩余格数与本轮记录冲突，请重新识别".into())
    } else if s.pending_frames < 2 {
        ("searching", "等待画面稳定".into())
    } else {
        ("ready", "棋盘已同步".into())
    };
    if manual {
        if s.refresh_deadline_ms.is_some_and(|d| now_ms() >= d) {
            s.refresh_deadline_ms = None;
            status = "error";
            message = "画面未能稳定，请等动画结束后重新刷新".into();
        } else if s.pending_frames >= 2 && s.pending_round.is_none() && s.full_cover_reads == 0 {
            s.refresh_deadline_ms = None;
            if status == "ready" {
                message = "手动快照已更新；翻格后请再次刷新".into();
            }
        }
    }
    if status == "ready" {
        s.remaining = hud.remaining;
        if opened > 0 {
            s.seen_opened = true;
        }
    }
    (status, message)
}

// Only a stable, directly observed, uncorrected row establishes a reference.
// Never feed restored dimensions back as measurements from the new raster.
fn remember_badges(s: &mut Session, a: &vision::Analysis, hud: &ocr::Hud, size: (u32, u32)) {
    if !s.recovery.card_edits() && hud.round.is_some() && hud.round == s.round {
        s.round_badges = Some(RoundBadges {
            size,
            shapes: a.shapes.clone(),
            artwork: a.card_fingerprints.clone(),
        });
    }
}

// On a resize, restore a single absent measurement only when its actual
// artwork still matches and the other observed slots agree. Neither counts
// nor Finish state are carried over. Do not override a new measured shape.
fn reuse_round_badge(s: &Session, a: &mut vision::Analysis, hud: &ocr::Hud, size: (u32, u32)) {
    let Some(saved) = &s.round_badges else { return };
    if size == saved.size || !a.present || s.pending_round.is_some() || s.recovery.card_edits()
        || hud.round.is_none() || hud.round != s.round
        || !hud.remaining.zip(s.remaining).is_some_and(|(new, old)| new <= old)
        || a.shapes.iter().filter(|shape| **shape == [0, 0]).count() != 1
        || a.shapes.iter().zip(&saved.shapes).any(|(now, old)| *now != [0, 0] && now != old)
    {
        return;
    }
    for (i, shape) in a.shapes.iter_mut().enumerate() {
        if *shape == [0, 0] && a.card_fingerprints[i].is_some()
            && a.card_fingerprints[i] == saved.artwork[i]
        {
            *shape = saved.shapes[i];
        }
    }
}

fn update_card_items(
    s: &mut Session,
    shapes: &[[u32; 2]],
    counts: [Option<u32>; 3],
    finish: [bool; 3],
) {
    s.items = (0..3)
        .map(|i| {
            let shape = shapes.get(i).copied().unwrap_or([0, 0]);
            ItemSpec {
                width: shape[0],
                height: shape[1],
                remaining_count: if finish[i] {
                    0
                } else {
                    counts[i].map_or(-1, |n| n as i32)
                },
            }
        })
        .collect();
    s.recovery.apply_cards(&mut s.items, finish);
    s.confirmed = valid_items(&s.items);
}
fn require_version(s: &Session, id: u64, round_epoch: u64, revision: u64) -> Result<(), String> {
    if s.id != id || s.round_epoch != round_epoch || s.revision != revision || s.latest.is_none() {
        Err("棋盘已变化，请核对当前画面后重试".into())
    } else {
        Ok(())
    }
}
#[tauri::command]
fn reset_round(app: tauri::AppHandle, expected_session: u64, expected_round_epoch: u64,
               expected_revision: u64) -> Result<(), String> {
    let state = app.state::<AppState>();
    let snapshot = {
        let mut s = state.session.lock().unwrap();
        require_version(&s, expected_session, expected_round_epoch, expected_revision)?;
        clear_round(&mut s);
        s.round = None;
        s.pending_round = None;
        s.round_reads = 0;
        recovery::request(&mut s)
    };
    hide_overlay(&app);
    let _ = app.emit_to("main", "capture-state", snapshot);
    Ok(())
}
#[tauri::command]
fn render_overlay(app: tauri::AppHandle, result: OverlayResult) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut s = state.session.lock().unwrap();
        if result.session_id != s.id
            || !geometry_current(&s)
            || result.round_epoch != s.round_epoch
            || result.revision != s.revision
            || s.latest.as_ref().is_none_or(|c| !c.can_solve() || c.provisional() != (result.precision == "reference"))
        {
            return Err("计算结果已过期".into());
        }
        let latest = s.latest.as_ref().unwrap();
        let mut expected_placements = Vec::new();
        for placement in latest.drawing_placements() {
            if !expected_placements.contains(placement) {
                expected_placements.push(placement.clone());
            }
        }
        let projected = latest.projection().ok_or("局部物品占格与棋盘不一致")?;
        if result.probabilities.len() != 45
            || result.cells.len() != 45
            || result
                .probabilities
                .iter()
                .any(|p| !p.is_finite() || *p < 0.0 || *p > 1.0)
            || result.cells != projected.0
            || result.inferred_placements != expected_placements
            || result
                .cells
                .iter()
                .zip(&result.probabilities)
                .any(|(cell, probability)| cell != "unknown" && *probability != 0.0
                    && !(latest.provisional() && matches!(cell.as_str(), "item0" | "item1" | "item2")))
        {
            return Err("概率或棋盘数据不一致".into());
        }
        s.result = Some(result);
        s.transition = None;
        s.calculating = false;
    }
    refresh_overlay(&app);
    Ok(())
}
#[tauri::command]
fn solver_failed(
    app: tauri::AppHandle,
    session_id: u64,
    round_epoch: u64,
    revision: u64,
    message: String,
) {
    let snapshot = {
        let state = app.state::<AppState>();
        let mut s = state.session.lock().unwrap();
        if require_version(&s, session_id, round_epoch, revision).is_err() {
            return;
        }
        s.recovery.forget_failed_solve();
        let previous = s.latest.as_ref().and_then(|c| c.review.clone());
        let mut snapshot = changed_snapshot(
            &mut s,
            "error",
            &format!("计算失败：{message}；可校正或重试"),
        );
        snapshot.review = previous.map(|mut review| {
            review.input = None;
            review
        });
        s.latest = Some(snapshot.clone());
        snapshot
    };
    let _ = app.emit_to("main", "capture-state", snapshot);
    refresh_overlay(&app);
}
#[tauri::command]
fn overlay_painted(app: tauri::AppHandle, session_id: u64, round_epoch: u64, revision: u64) {
    // Preserve the WebView paint acknowledgement without recording frame history.
    let _ = (app, session_id, round_epoch, revision);
}

// An unchanged image may suppress work only *after* the state machine
// has seen the requisite independent captures. Never freeze a pending
// round, reference import, first observation or manual refresh.
fn stable_inputs(s: &Session, snap: &CaptureState, stage: &str) -> bool {
    if s.profile.update_mode != UpdateMode::Auto
        || s.paused
        || s.cover_selection.is_some()
        || s.pending_round.is_some()
        || s.full_cover_reads != 0
        || !matches!(s.resume, ResumeFrame::None)
    {
        return false;
    }
    if stage == "geometry" {
        return snap.content_rect_px.is_none() && s.geometry.content_settled();
    }
    if stage == "activity" {
        return snap.status == "uncertain";
    }
    s.geometry.ready()
        && s.pending_frames >= 2
        && matches!(snap.status.as_str(), "ready" | "waiting_item" | "uncertain")
}

struct Capturer {
    registration: registration::Tracker,
    card_canvas: Option<[f64; 4]>,
    lane: ml_shadow::Lane,
    app: tauri::AppHandle,
    id: u64,
    generation: u64,
    hwnd: i64,
    last: Instant,
    reader: ocr::Reader,
    evidence: frame_evidence::FrameEvidence,
    change: FrameChange,
    confirming: bool,
    hud: ocr::Hud,
    active: bool,
    preview: PreviewThrottle,
}

fn same_play(before: &ocr::Hud, now: &ocr::Hud) -> bool {
    before.remaining.is_some() && before.remaining == now.remaining
        && before.round == now.round && before.counts == now.counts
        && before.error.is_none() && now.error.is_none()
}

fn stable_grid(previous: Rect, measured: [f64; 4], (w, h): (u32, u32)) -> [f64; 4] {
    // A check mark can change which separators contribute to the fit. Pin
    // all four edges to the last published grid within one raster pixel;
    // don't round every new fit independently or accumulate drift.
    let [x, y, width, height] = measured;
    let dx = x - previous.x;
    let dy = y - previous.y;
    // The normalized coordinates have a handful of rounding operations.
    // Budget a few ulps, not a fraction of a raster pixel.
    let pixel = |side: u32| 1. / side as f64 + 8. * f64::EPSILON;
    if dx.abs().max((dx + width - previous.width).abs()) <= pixel(w)
        && dy.abs().max((dy + height - previous.height).abs()) <= pixel(h)
    {
        previous.array()
    } else {
        measured
    }
}

fn resume_observation_is_compatible(earlier: &ocr::Hud, current: &ocr::Hud) -> bool {
    earlier.round.as_ref().is_some_and(|round| {
        !round.is_empty() && current.round.as_ref() == Some(round)
    }) && earlier.remaining.zip(current.remaining)
        .is_some_and(|(before, now)| before >= now)
        && earlier.counts.iter().zip(&current.counts).all(|(before, now)| {
            before.zip(*now).is_some_and(|(before, now)| before >= now)
        })
}

fn prepare_resume_frame(path: &Path, manual_samples: bool) -> Result<ResumeFrame, String> {
    let image = image::open(path)
        .map_err(|error| format!("无法读取启动参考图：{error}"))?
        .to_rgba8();
    let content = vision::locate_content(&image).ok_or("启动参考图未定位到寻宝棋盘")?;
    let hud = ocr::read_in_content(&image, content);
    if hud.remaining != Some(45) {
        return Ok(ResumeFrame::Earlier(EarlierFrame { image, content, hud }));
    }
    if manual_samples {
        return Err("已使用手动盖面样本，不导入启动参考图".into());
    }
    if let Some(error) = hud.error {
        return Err(format!("启动参考图读数失败：{error}"));
    }
    let round = hud.round.filter(|round| !round.is_empty()).ok_or("未读到启动参考图轮次")?;
    let seed = vision::OpenCoverSeed::from_initial(&image, content, hud.remaining, hud.counts)?;
    Ok(ResumeFrame::Opening { seed: Arc::new(seed), round, witness: None })
}

fn observe_cover_match(
    witness: &mut Option<(CoverResumeMatch, Instant)>,
    observation: CoverResumeMatch,
    captured: Instant,
) -> bool {
    let confirmed = witness.is_some_and(|(previous, stamp)| {
        previous == observation && captured > stamp
    });
    *witness = Some((observation, captured));
    confirmed
}

fn cover_resume_snapshot(
    s: &mut Session,
    (width, height): (u32, u32),
    observed_ms: u64,
    content: Option<[f64; 4]>,
) -> CaptureState {
    let deadline = s.refresh_deadline_ms;
    let mut snap = if content.is_none() {
        // This rectangle had no independent live locator. Never retain it
        // after revoking the candidate, even for overlay positioning.
        s.geometry.observe_content(None);
        changed_snapshot(s, "uncertain", "未定位到清晰的游戏内容区，请检查遮挡或窗口尺寸")
    } else {
        let mut waiting = changed_snapshot(s, "searching", "等待画面稳定");
        // One manual refresh covers both independent observations.
        s.refresh_deadline_ms = deadline;
        waiting.refreshing = deadline.is_some();
        waiting
    };
    snap.width = width;
    snap.height = height;
    snap.content_rect_px = content;
    snap.captured_at_ms = Some(observed_ms);
    snap.board = None;
    snap.cells = vec!["uncertain".into(); 45];
    snap.remaining = None;
    snap.confirmed = false;
    snap.completed_objects.clear();
    snap.candidate_constraints.clear();
    s.latest = Some(snap.clone());
    snap
}

#[cfg(test)]
fn encode_preview(img: &RgbaImage) -> Result<String, NativeError> {
    Ok(format!("data:image/jpeg;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(preview::encode(img)?)))
}

impl Capturer {
    fn publish_snapshot(
        &mut self,
        mut snap: CaptureState,
        img: RgbaImage,
        force_preview: bool,
        observed_ms: u64,
        work_started: Instant,
        stage: &str,
    ) -> Result<(), NativeError> {
        let key = PreviewKey {
            revision: snap.revision,
            dimensions: (snap.width, snap.height),
            content: snap.content_rect_px.map(|r| r.map(f64::to_bits)),
            board: snap.board.map(|r| [r.x, r.y, r.width, r.height].map(f64::to_bits)),
            status: snap.status.clone(),
            message: snap.message.clone(),
        };
        let force = force_preview || snap.frame_url.is_empty();
        let same_pixels = self.change == FrameChange::Identical;
        // A recheck has already run the ordinary HUD, tile, item and session
        // gates. Only an unchanged ready revision can suppress a second UI
        // update. Never reuse a deferred preview or the previous round.
        let revalidated = self.change == FrameChange::Recheck && !force
            && snap.status == "ready" && self.preview.is_current(&key);
        let reuse_preview = revalidated || (!force && same_pixels && self.preview.can_reuse(&key));
        let update_preview = !reuse_preview
            && self
                .preview
                .needs_preview(observed_ms, &key, force || same_pixels);
        let profile_board = {
            let state = self.app.state::<AppState>();
            let s = state.session.lock().unwrap();
            s.profile.board.map(Rect::array)
        };
        // Build lossless normalized tiles from this same raw frame, never
        // from the downscaled JPEG preview. An unrecognized board can still
        // provide header/card-validated proposals for the player to inspect.
        let cover_candidates = if update_preview && stage != "notice" {
            vision::sample_cover_candidates(&img, snap.content_rect_px, profile_board)
        } else { None };
        let jpeg = update_preview.then(|| preview::encode(&img)).transpose()?;
        let state = self.app.state::<AppState>();
        let settled;
        {
            let mut s = state.session.lock().unwrap();
            // Encoding runs outside the session lock. Never publish after an
            // edit, pause, resize, stop, or a newer user connection invalidates it.
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != snap.revision || s.round_epoch != snap.round_epoch
                || s.paused || s.cover_selection.is_some()
                || s.geometry.window != Some(window_geometry(self.hwnd)) {
                return Ok(());
            }
            s.checking_pixels = false;
            s.analysis_ms = work_started.elapsed().as_millis() as u64;
            // Give a missing model reply one fresh observation before memoizing
            // the failure. A genuine ambiguous prediction needs new evidence.
            let transient = matches!(stage, "model_pending" | "native_pending")
                && self.lane.prediction.is_none() && snap.board.is_some()
                && self.app.state::<ml_shadow::Shadow>().available();
            settled = (stable_inputs(&s, &snap, stage) && !(transient && s.pending_frames == 2))
                || (stage == "ocr" && same_pixels);
            self.confirming = stage == "motion" || (stage != "notice" && !settled
                && (snap.status == "searching" || s.pending_frames == 1));
            if !self.confirming || stage != "model" {
                self.lane.confirmation = Default::default();
            }
            if let Some(bytes) = jpeg {
                // Only make the frame addressable after the version check.
                snap.frame_url = state.previews.lock().unwrap().install(bytes);
                s.cover_candidates = cover_candidates.map(|samples| CoverCandidates {
                    token: COVER_TOKENS.fetch_add(1, Ordering::Relaxed),
                    session_id: s.id,
                    generation: s.capture.generation,
                    round_epoch: s.round_epoch,
                    samples,
                });
            }
            s.latest = Some(snap.clone());
        }
        let preview_current = update_preview || reuse_preview;
        if preview_current {
            self.preview.published(observed_ms, key);
        } else {
            self.preview.defer();
        }
        if stage == "notice" {
            self.evidence.hold_notice(snap.revision);
        } else if stage == "selection" {
            // Retain the verified unmarked pixels, not this preview's ticks.
        } else if snap.update_mode == UpdateMode::Auto
            && (snap.board.is_some() || settled || stage == "ocr")
        {
            self.evidence.remember_layout(
                snap.revision,
                &img,
                snap.content_rect_px,
                self.card_canvas,
                snap.board.map(Rect::array),
                settled && preview_current,
            );
            if stage == "motion" {
                // A deferred native pass is never a settled observation.
                self.evidence.wait_for_motion();
            } else if snap.status == "ready" && snap.confirmed && snap.review.is_none() {
                if let Some(grid) = snap.board {
                    self.evidence.arm(grid.array(), &snap.cells);
                }
            }
        } else {
            self.evidence = Default::default();
        }
        if !revalidated {
            let _ = self.app.emit_to("main", "capture-state", &snap);
            refresh_overlay(&self.app);
        }
        Ok(())
    }
}
impl GraphicsCaptureApiHandler for Capturer {
    type Flags = (tauri::AppHandle, u64, u64, i64);
    type Error = NativeError;
    fn new(ctx: Context<Self::Flags>) -> Result<Self, Self::Error> {
        Ok(Self::with_window(ctx.flags))
    }
    fn on_closed(&mut self) -> Result<(), Self::Error> {
        self.capture_closed()
    }
    fn on_frame_arrived(
        &mut self,
        frame: &mut Frame,
        control: InternalCaptureControl,
    ) -> Result<(), Self::Error> {
        let interval = if self.confirming {
            FRAME_INTERVAL_MS / 2
        } else {
            FRAME_INTERVAL_MS
        };
        if self.last.elapsed() < Duration::from_millis(interval) {
            return Ok(());
        }
        self.confirming = false;
        self.last = Instant::now();
        let observed_ms = now_ms();
        let state = self.app.state::<AppState>();
        let (width, height) = (frame.width(), frame.height());
        let (manual, expected_revision, active, first_refresh) = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd) {
                control.stop();
                return Ok(());
            }
            s.last_frame_ms = observed_ms;
            s.no_frame_error_reported = false;
            // Minimize is a visibility change, not a new game resolution.
            if window_minimized(self.hwnd) {
                s.resume.interrupt_confirmation();
                self.active = false;
                return Ok(());
            }
            let window_changed =
                observe_capture_window(&mut s, window_geometry(self.hwnd), observed_ms);
            let frame_changed = if capture_current(&s, self.id, self.generation, self.hwnd) {
                observe_capture_frame(&mut s, width, height, observed_ms)
            } else {
                false
            };
            if window_changed || frame_changed {
                let snapshot = geometry_changed(&mut s);
                let _ = self.app.emit_to("main", "capture-state", snapshot);
                refresh_overlay(&self.app);
            }
            if !capture_current(&s, self.id, self.generation, self.hwnd) {
                self.active = false;
                return Ok(());
            }
            if !frame_requested(&s) {
                // Manual idle frames never enter pixel copy, OCR or recognition.
                s.resume.interrupt_confirmation();
                self.active = false;
                self.evidence = Default::default();
                return Ok(());
            }
            if !s.geometry.frame_stable() {
                self.confirming = true;
                return Ok(());
            }
            let manual = s.profile.update_mode == UpdateMode::Manual || s.refresh_deadline_ms.is_some();
            let active = !s.paused && (manual || foreground(self.hwnd));
            if !active {
                s.resume.interrupt_confirmation();
            }
            (manual, s.revision, active, manual && s.pending_frames == 0)
        };
        let resumed = active && !self.active;
        self.active = active;
        if !active {
            return Ok(());
        }
        if resumed || first_refresh {
            self.reader = ocr::Reader::default();
            self.evidence = Default::default();
        }
        let work_started = Instant::now();
        let mut buffer = frame.buffer()?;
        let pitch = buffer.row_pitch() as usize;
        let mapped = buffer.as_raw_buffer();
        self.change = if manual {
            FrameChange::Changed
        } else {
            self.evidence.compare(expected_revision, (width, height), mapped, pitch)
        };
        if self.change == FrameChange::Identical && self.evidence.settled {
            // The heartbeat above is current; this is not a new UI/solver job.
            return Ok(());
        }
        // Copy once even when WGC pads rows. Release the GPU mapping before
        // OCR, matching and presentation; never retain a borrowed frame.
        let stride = width as usize * 4;
        let raw = if pitch == stride {
            mapped.to_vec()
        } else {
            let mut pixels = Vec::with_capacity(stride * height as usize);
            for row in mapped.chunks_exact(pitch) {
                pixels.extend_from_slice(&row[..stride]);
            }
            pixels
        };
        drop(buffer);
        let Some(img) = RgbaImage::from_raw(width, height, raw) else {
            return Err("无效的 WGC RGBA 帧".into());
        };
        self.read_pixels(img, expected_revision, resumed, first_refresh, manual, observed_ms, work_started)
    }
}

impl Capturer {
    fn with_window(flags: (tauri::AppHandle, u64, u64, i64)) -> Self {
        Self {
            lane: ml_shadow::Lane::default(),
            registration: registration::Tracker::default(),
            card_canvas: None,
            app: flags.0,
            id: flags.1,
            generation: flags.2,
            hwnd: flags.3,
            last: Instant::now() - Duration::from_secs(2),
            reader: ocr::Reader::default(),
            evidence: Default::default(),
            change: FrameChange::Changed,
            confirming: false,
            hud: ocr::Hud::default(),
            active: false,
            preview: PreviewThrottle::default(),
        }
    }

    // Process the unpacked WGC frame before localization.
    fn read_pixels(&mut self, mut img: RgbaImage, expected_revision: u64, resumed: bool,
                   first_refresh: bool, manual: bool, observed_ms: u64, work_started: Instant)
        -> Result<(), NativeError>
    {
        let state = self.app.state::<AppState>();
        let (width, height) = img.dimensions();
        let (locator, mut opening, request, epoch, register, has_activity) = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision
                || !frame_requested(&s)
            {
                return Ok(());
            }
            if self.change == FrameChange::Changed
                && !manual
                && resumed
                && s.latest.as_ref().is_some_and(|snap| snap.status == "ready")
            {
                // Hide a possible flip immediately, including while waiting
                // for a solver reply. Minor compositing drift is rechecked
                // without toggling the native window on every frame.
                s.checking_pixels = true;
                refresh_overlay(&self.app);
            }
            let request = if matches!(s.resume, ResumeFrame::File(_)) {
                match std::mem::take(&mut s.resume) {
                    ResumeFrame::File(path) => Some((path, !s.cover_samples.is_empty())),
                    _ => unreachable!(),
                }
            } else { None };
            // A user retry must bypass both failed digit caches and a settled frame.
            if std::mem::take(&mut s.recovery.fresh) {
                s.activity.interrupt();
                self.reader = Default::default();
                self.hud = Default::default();
                self.evidence = Default::default();
                self.registration = Default::default();
                self.lane.confirmation = Default::default();
            }
            let register = s.profile.board.is_none() && !s.recovery.card_edits()
                && request.is_none() && matches!(s.resume, ResumeFrame::None);
            if resumed { s.activity.interrupt(); }
            (Arc::clone(&s.recognizer), s.resume.opening(), request, s.round_epoch, register,
             s.activity.active() && s.cover_samples.is_empty())
        };
        // These fast paths run only on a matching capture revision. An edit,
        // resume, resize or explicit refresh must go through recognition.
        if !manual && request.is_none() && !first_refresh {
            if self.change == FrameChange::Turning {
                self.evidence.note_motion(&img);
                self.confirming = true;
                self.lane.used_fallback = false;
                return Ok(());
            }
            if self.evidence.cold_notice(&img) {
                self.change = FrameChange::Notice;
            }
            let notice = self.change == FrameChange::Notice;
            let returning = self.change == FrameChange::Changed
                && self.evidence.matches_suspended(expected_revision, &img);
            if notice || returning || (self.change == FrameChange::Changed
                && self.evidence.selection_only(expected_revision, &img))
            {
                let mut s = state.session.lock().unwrap();
                if !capture_current(&s, self.id, self.generation, self.hwnd)
                    || s.revision != expected_revision || !frame_requested(&s) || s.paused
                {
                    return Ok(());
                }
                let mut snap = if notice {
                    if self.evidence.still_obscured() { return Ok(()); }
                    self.evidence.suspend(&s);
                    self.lane.prediction = None;
                    s.activity.interrupt();
                    s.resume.interrupt_confirmation();
                    self.lane.confirmation = Default::default();
                    unlocated_snapshot(&mut s, "searching", "等待翻格确认", None)
                } else if returning {
                    let Some(snap) = self.evidence.resume(&mut s) else {
                        self.confirming = true;
                        return Ok(());
                    };
                    s.started_ms = observed_ms;
                    snap
                } else {
                    self.change = FrameChange::Selection;
                    s.latest.clone().ok_or("缺少已确认的棋盘")?
                };
                snap.width = width;
                snap.height = height;
                snap.captured_at_ms = Some(observed_ms);
                self.lane.used_fallback = false;
                drop(s);
                return self.publish_snapshot(snap, img, true, observed_ms, work_started,
                    if notice { "notice" } else { "selection" });
            }
        }
        // Registration proposes coordinates only. Keep all the existing
        // identity/quantity/placement checks and the two-frame confirmation.
        if !register {
            self.registration = Default::default();
        } else if self.registration.align(&mut img, epoch) && !manual && !resumed {
            self.change = self.evidence.compare(expected_revision, (width,height),
                                                img.as_raw(), width as usize * 4);
            // Sparse matches alone never authorize result reuse.
            if self.change == FrameChange::Identical && self.evidence.settled {
                return Ok(());
            }
        }
        if let Some((path, manual_samples)) = request {
            // Resolve the requested PNG once on the capture worker, before a
            // cold half-board needs this reference even to locate its HUD.
            let prepared = prepare_resume_frame(&path, manual_samples);
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision || !frame_requested(&s) || s.paused
            {
                return Ok(());
            }
            match prepared {
                Ok(ready) => {
                    opening = ready.opening();
                    if opening.is_some() {
                        s.resume_note = Some("已读取开局盖面，等待实时棋盘核对".into());
                    }
                    s.resume = ready;
                }
                Err(error) => s.resume_note = Some(error),
            }
        }
        let (measured, seed_allowed) = {
            let mut reader = locator.lock().unwrap();
            (reader.locate_with_readers(&img, ocr::printed_remaining, ocr::paired_fraction), reader.can_install_cover_seed())
        };
        // Old textured covers are a locator aid, not a permanent prerequisite.
        // Only a live connected round may need this extra, independent probe.
        let measured = if measured.is_none() && has_activity {
            vision::locate_unseeded(&img, ocr::printed_remaining, ocr::paired_fraction)
        } else { measured };
        let ordinary_content = measured.map(|pair| pair.board);
        let content = ordinary_content.or_else(|| {
            if !seed_allowed { return None; }
            opening.as_ref().and_then(|(seed, _)| seed.locate_content(&img))
        });
        self.card_canvas = measured.map(|layout| layout.cards).or(content);
        let (content, expected_revision, work_window) = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision
                || !frame_requested(&s)
            {
                return Ok(());
            }
            if !window_minimized(self.hwnd)
                && observe_capture_window(&mut s, window_geometry(self.hwnd), now_ms())
            {
                let snapshot = geometry_changed(&mut s);
                drop(s);
                let _ = self.app.emit_to("main", "capture-state", snapshot);
                refresh_overlay(&self.app);
                return Ok(());
            }
            if s.geometry.observe_layout(content, self.card_canvas) {
                geometry_changed(&mut s);
            }
            if !s.geometry.ready() {
                self.reader = ocr::Reader::default();
                let mut snap = s.latest.clone().unwrap();
                snap.width = width;
                snap.height = height;
                snap.content_rect_px = content;
                snap.captured_at_ms = Some(observed_ms);
                if content.is_none() && s.geometry.content_settled() {
                    snap.status = "uncertain".into();
                    snap.message = if s.cover_samples.is_empty() {
                        "未定位到清晰的游戏内容区，请检查遮挡或窗口尺寸"
                    } else {
                        "未翻开样本不匹配，请检查画面或更新样本"
                    }
                    .into();
                    snap.refreshing = false;
                    s.refresh_deadline_ms = None;
                }
                drop(s);
                return self.publish_snapshot(
                    snap,
                    img,
                    manual || resumed,
                    observed_ms,
                    work_started,
                    "geometry",
                );
            }
            // Use this frame's measured transform for every reader.
            (content.unwrap(), s.revision, s.geometry.window)
        };
        // Numbers and pixels must come from the same frame, including immediately
        // after finishing an object. No old OCR count is paired with fresh art.
        let layout = measured.unwrap_or_else(|| vision::Layout::original(content));
        if register {
            registration::align_art(&mut img, layout.cards);
        }
        let hud = {
            let shadow = self.app.state::<ml_shadow::Shadow>();
            let deadline = Instant::now() + ml_shadow::AUTO_WAIT;
            self.reader.read_layout(&img, layout, Some(&mut |crop| shadow.read_count(crop, deadline)))
        };
        let raw_remaining = hud.remaining;
        let mut hud = hud;
        let mut scene = vision::activity::Scene::read(
            &img, layout, hud.round.as_deref(), raw_remaining, hud.counts,
        );
        // Check the raw tray before a prior round's corrections can rewrite
        // the counter, bridge a missing reading, or pin an obsolete item.
        let expected_revision = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision || !frame_requested(&s)
            {
                return Ok(());
            }
            use vision::activity::Decision;
            match s.activity.observe(&mut scene, || {
                hud.error.is_none() && hud.counts.iter().all(Option::is_some)
                    && vision::activity::complete_tray(&img, layout)
            }) {
                Decision::Same => {}
                check @ (Decision::Checking | Decision::Incomplete) => {
                    let (status, message, deadline) = if check == Decision::Incomplete {
                        ("uncertain", "新棋盘的物品栏未读清，请移开遮挡后重新识别", None)
                    } else {
                        ("searching", "正在确认新棋盘", s.refresh_deadline_ms)
                    };
                    let mut snap = unlocated_snapshot(&mut s, status, message, deadline);
                    snap.width = width;
                    snap.height = height;
                    snap.content_rect_px = Some(content);
                    snap.captured_at_ms = Some(observed_ms);
                    drop(s);
                    return self.publish_snapshot(snap, img, true, observed_ms, work_started, "activity");
                }
                Decision::Changed => {
                    clear_round(&mut s);
                    s.round = hud.round.clone();
                    s.pending_round = None;
                    s.round_reads = 0;
                    self.reader = Default::default();
                    self.hud = Default::default();
                    self.lane = Default::default();
                    self.registration = Default::default();
                    self.evidence = Default::default();
                    self.change = FrameChange::Changed;
                }
            }
            s.recovery.apply_header(&mut hud, layout.peer.is_some());
            s.revision
        };
        let unchanged_play = !resumed && !first_refresh && same_play(&self.hud, &hud);
        self.hud = hud;
        if let Some(error) = &self.hud.error {
            let snapshot = {
                let mut s = state.session.lock().unwrap();
                if !capture_current(&s, self.id, self.generation, self.hwnd)
                    || s.revision != expected_revision || !frame_requested(&s)
                {
                    return Ok(());
                }
                s.resume.interrupt_confirmation();
                // A window with obscured or conflicting labels is still connected.
                let status = if self.hud.round_pending || self.hud.fraction_pending { "uncertain" } else { "error" };
                let mut snapshot = changed_snapshot(&mut s, status, error);
                snapshot.width = width;
                snapshot.height = height;
                snapshot.content_rect_px = Some(content);
                snapshot.captured_at_ms = Some(observed_ms);
                snapshot.confirmed = false;
                snapshot.board = None;
                snapshot.cells = vec!["uncertain".into(); 45];
                snapshot.completed_objects.clear();
                snapshot.candidate_constraints.clear();
                snapshot.card_fingerprints = Default::default();
                snapshot.reference_ready = [false; 3];
                snapshot.finish = [false; 3];
                snapshot.items = unread_items();
                for (index, item) in snapshot.items.iter_mut().enumerate() {
                    item.remaining_count = self.hud.counts.get(index).copied().flatten()
                        .and_then(|count| i32::try_from(count).ok()).unwrap_or(-1);
                }
                // Neither paired crop has a corroborating board on an OCR error.
                snapshot.remaining = self.hud.remaining.filter(|_| layout.peer.is_none());
                snapshot.round = self.hud.round.clone();
                s.latest = Some(snapshot.clone());
                snapshot
            };
            return self.publish_snapshot(snapshot, img, manual || resumed,
                observed_ms, work_started, "ocr");
        }
        let calibration = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision
                || !frame_requested(&s)
            {
                return Ok(());
            }
            if !window_minimized(self.hwnd)
                && observe_capture_window(&mut s, window_geometry(self.hwnd), now_ms())
            {
                let snapshot = geometry_changed(&mut s);
                drop(s);
                let _ = self.app.emit_to("main", "capture-state", snapshot);
                refresh_overlay(&self.app);
                return Ok(());
            }
            // In the ML build a transient check mark must not hide the
            // whole window. Keep the last paint until we have a tile mask.
            s.profile.board.map(|r| {
                let [x, y, w, h] = vision::layout_region(content, vision::LayoutAnchor::Center);
                [
                    (x + r.x * w) / width as f64,
                    (y + r.y * h) / height as f64,
                    r.width * w / width as f64,
                    r.height * h / height as f64,
                ]
            })
        };

        if let Some((seed, round)) = opening {
            let proof = match (self.hud.round.as_deref(), self.hud.remaining, self.hud.counts) {
                _ if !seed_allowed => Some(Err("已有盖面参考，不导入启动参考图".to_owned())),
                (Some(now), _, _) if now != round => Some(Err("启动参考图与当前棋盘轮次不同".into())),
                (Some(_), Some(remaining), [Some(a), Some(b), Some(c)]) => Some(
                    seed.verify_current(&img, content, calibration, Some(remaining), self.hud.counts)
                        .map(|covered| CoverResumeMatch {
                            generation: self.generation, covered, remaining, counts: [a, b, c],
                        }),
                ),
                _ => None,
            };
            let mut reader = locator.lock().unwrap();
            let mut s = state.session.lock().unwrap();
            // Match expensive work to the original session and window.
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision || !frame_requested(&s) || s.paused
                || s.geometry.window != work_window || !s.geometry.ready()
                || window_minimized(self.hwnd) || work_window != Some(window_geometry(self.hwnd))
                || !matches!(&s.resume, ResumeFrame::Opening { seed: current, .. } if Arc::ptr_eq(current, &seed))
            {
                return Ok(());
            }
            let proof = if s.pending_round.is_some()
                || s.round.as_ref().is_some_and(|current| current != &round)
            {
                Some(Err("启动参考图和当前连接不是同一轮".into()))
            } else { proof };
            let mut waiting = false;
            let mut installed = false;
            let rejection = match proof {
                None => {
                    s.resume.interrupt_confirmation();
                    waiting = ordinary_content.is_none();
                    None
                }
                Some(Err(error)) => Some(error),
                Some(Ok(observation)) => {
                    let ResumeFrame::Opening { witness, .. } = &mut s.resume else { unreachable!() };
                    if !observe_cover_match(witness, observation, self.last) {
                        s.resume_note = Some("开局盖面已匹配一帧，等待下一帧核对".into());
                        waiting = true;
                        None
                    } else if reader.install_cover_seed(&seed) {
                        s.resume = ResumeFrame::None;
                        s.resume_note = Some("开局盖面已由两帧实时画面确认".into());
                        installed = true;
                        None
                    } else {
                        Some("已有盖面参考，不导入启动参考图".into())
                    }
                }
            };
            if let Some(reason) = rejection {
                s.resume = ResumeFrame::None;
                s.resume_note = Some(reason);
            }
            let snapshot = if waiting {
                Some(cover_resume_snapshot(&mut s, (width, height), observed_ms, Some(content)))
            } else if !installed && ordinary_content.is_none() {
                Some(cover_resume_snapshot(&mut s, (width, height), observed_ms, None))
            } else {
                None
            };
            drop(s);
            drop(reader);
            if let Some(snapshot) = snapshot {
                return self.publish_snapshot(snapshot, img, manual || resumed,
                    observed_ms, work_started, "cover_resume");
            }
        }

        let (recognizer, work_revision, work_epoch, earlier, tracking) = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != expected_revision || !frame_requested(&s) || s.paused
            {
                return Ok(());
            }
            // Provisional content never advances the round or supplies solver inputs.
            observe_round(&mut s, self.hud.round.clone());
            let earlier = if self.hud.round.is_some() && self.hud.remaining.is_some()
                && self.hud.counts.iter().all(Option::is_some)
                && matches!(s.resume, ResumeFrame::Earlier(_))
            {
                match std::mem::take(&mut s.resume) {
                    ResumeFrame::Earlier(earlier)
                        if resume_observation_is_compatible(&earlier.hud, &self.hud) => Some(earlier),
                    _ => None,
                }
            } else { None };
            (Arc::clone(&s.recognizer), s.revision, s.round_epoch, earlier, s.recovery.tracking())
        };
        // Keep the historical partial-item handoff for non-opening screenshots.
        // It still earns its own recognition and the live tracker rechecks it.
        if let Some(earlier) = earlier {
            let mut reader = recognizer.lock().unwrap();
            let observation = reader.analyze_completed_in_content(
                &earlier.image, earlier.content, None, earlier.hud.remaining, earlier.hud.counts,
            );
            let _ = reader.resolve_partial(
                &earlier.image, &observation, Some(earlier.content), earlier.hud.counts,
            );
        }
        // An edit never overwrites the reader's cache. Only the local frame
        // uses this baseline; new covers must also pass the final mask check.
        if let Some(track) = tracking {
            self.hud.remaining = Some(track.hint());
        }
        let mut analysis = recognizer.lock().unwrap().analyze_layout(
            &img,
            layout,
            calibration,
            self.hud.remaining,
            self.hud.counts,
            tracking.and_then(|track| track.covered()),
        );
        // A tracked total below 45 can make the native count check reject a
        // new opening. Detect the full, unedited grid before applying old pins.
        let fresh_board = raw_remaining == Some(45) && analysis.finish == [false; 3]
            && (analysis.fresh_initial_grid || (tracking.is_some() && analysis.board.is_some()
                && analysis.cells.len() == 45 && analysis.cells.iter().all(|c| c == "unknown")));
        let native_count = tracking.and_then(|t| t.observed_count(&analysis, raw_remaining));
        if let Some(n) = native_count {
            self.hud.remaining = Some(n);
        }
        let measured_badges = analysis.shapes.iter().all(|sh| !sh.contains(&0));
        let (partial_analysis, partial_counts, display_grid) = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != work_revision
                || s.round_epoch != work_epoch
                || !frame_requested(&s)
            {
                return Ok(());
            }
            // The model and the native fallback both read this frame's
            // measured grid. Only the published geometry may stay pinned.
            let display_grid = match (s.latest.as_ref().and_then(|snap| snap.board), analysis.board) {
                (Some(old), Some(now)) if unchanged_play => Some(stable_grid(old, now, (width, height))),
                _ => analysis.board,
            };
            s.recovery.corrected_finish(&mut analysis, self.hud.counts);
            reuse_round_badge(&s, &mut analysis, &self.hud, (width, height));
            update_card_items(&mut s, &analysis.shapes, self.hud.counts, analysis.finish);
            if s.recovery.card_edits() {
                let session = &mut *s;
                session.recovery.follow_counts(&mut session.items, self.hud.counts, &analysis.cells);
                session.confirmed = valid_items(&session.items);
            }
            let mut corrected = analysis.clone();
            corrected.shapes = s.items.iter().map(|i| [i.width, i.height]).collect();
            let counts = std::array::from_fn(|i| {
                s.items
                    .get(i)
                    .and_then(|item| u32::try_from(item.remaining_count).ok())
            });
            (corrected, counts, display_grid)
        };
        // Reuse the same content transform and current confirmed item corrections.
        // The matcher never writes its footprints back into observed cell labels.
        let motion_pending;
        let (mut analysis, partial, mut review) = {
            let deadline = state.session.lock().unwrap().refresh_deadline_ms;
            self.lane.used_fallback = false;
            if resumed || first_refresh {
                self.lane.confirmation = Default::default();
            }
            let model = self.app.state::<ml_shadow::Shadow>();
            let mut predict = |remaining| model.predict(
                &img, &partial_analysis,
                // Count covers without using the edited number to choose
                // which uncertain edge pixels to reclassify as covers.
                layout.cards, partial_counts, remaining, self.hud.remaining_ocr || tracking.is_some(),
                deadline, work_epoch, &mut self.lane.confirmation);
            self.lane.prediction = predict(self.hud.remaining);
            if let (Some(track), Some(first)) = (tracking, self.lane.prediction.as_ref()) {
                if first["reason"] == "cover_count_mismatch" && native_count.is_none() {
                    if let Some(n) = track.model_count(first) {
                        // Only the cover count changed. Run the placement pass
                        // once with that count on these exact same pixels.
                        self.hud.remaining = Some(n);
                        self.lane.prediction = predict(Some(n));
                    }
                }
            }
            let selected = ml_shadow::primary(&partial_analysis, self.lane.prediction.as_ref(),
                partial_counts, self.hud.remaining);
            // The new route needs a confirmed board and an independent
            // count of covers. Neither a proposed projection nor native
            // fallback may turn an OCR disagreement into a recommendation.
            let require_confirmation = selected.is_none() && if tracking.is_some() {
                layout.peer.is_some()
            } else {
                self.hud.remaining_ocr
            };
            let review = if !require_confirmation && selected.is_none() && partial_analysis.board.is_some() {
                let items: Vec<_> = partial_analysis.shapes.iter().zip(partial_counts)
                    .map(|(shape, n)| ItemSpec { width: shape[0], height: shape[1],
                        remaining_count: n.map_or(-1, |n| n as i32) }).collect();
                self.lane.prediction.as_ref().and_then(|p| BoardReview::from_model(p, &items, self.hud.remaining))
            } else { None };
            // The uncovered tile can appear before its counter changes.
            // Do not run the parallel rectangle search on moving, contradictory
            // evidence. Reinspect the very next observation, including an
            // identical one; persistent ambiguity still gets the real fallback.
            motion_pending = !manual && selected.is_none() && !require_confirmation
                && partial_analysis.board.is_some() && self.change == FrameChange::Changed
                && ml_shadow::needs_fallback(review.as_ref())
                && self.lane.prediction.as_ref().is_some_and(|p| p["reason"] == "cover_count_mismatch");
            if let Some((mut a, result)) = selected {
                if a.completed_objects.is_empty() && a.cells.iter().any(|c| c=="completed") {
                    recognizer.lock().unwrap().measure_finished(&img,&mut a);
                }
                (a, result, None)
            } else if require_confirmation || motion_pending {
                self.hud.remaining = None;
                analysis.present = false;
                analysis.message = if self.lane.prediction.as_ref()
                    .is_some_and(|p| p["reason"] == "cover_count_mismatch") {
                    "翻格数量与画面尚未一致".into()
                } else {
                    "等待画面稳定".into()
                };
                let message = analysis.message.clone();
                (analysis, vision::partial::Recognition {
                    complete: false, placements: Vec::new(), message,
                }, None)
            } else if ml_shadow::needs_fallback(review.as_ref()) {
                let result = recognizer.lock().unwrap().resolve_partial(
                    &img, &partial_analysis, Some(layout.cards), partial_counts);
                self.lane.used_fallback = true;
                (analysis, result, review)
            } else {
                (analysis, vision::partial::Recognition {
                    complete: false, placements: Vec::new(), message: "模型预览".into(),
                }, review)
            }
        };
        analysis.board = display_grid;
        let mut partial_placements: Vec<InferredPlacement> = if partial.complete {
            partial
                .placements
                .iter()
                .map(|p| InferredPlacement {
                    item_index: p.item_index,
                    x: p.x,
                    y: p.y,
                    width: p.width,
                    height: p.height,
                })
                .collect()
        } else {
            Vec::new()
        };
        let snapshot = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd)
                || s.revision != work_revision
                || s.round_epoch != work_epoch
                || !frame_requested(&s)
                || s.paused
                || s.geometry.window != work_window
                || work_window != Some(window_geometry(self.hwnd))
                || !s.geometry.ready()
            {
                return Ok(());
            }
            s.last_frame_ms = now_ms();
            s.analysis_ms = work_started.elapsed().as_millis() as u64;
            let manual_deadline = s.refresh_deadline_ms;
            let all_covered = fresh_board || full_cover_observed(&analysis, raw_remaining);
            if observe_full_cover(&mut s, all_covered) {
                // Do not publish analysis built with the previous round's cache.
                let mut snap = changed_snapshot(&mut s, "searching", "新轮次，重新读取卡片");
                if manual {
                    s.refresh_deadline_ms = manual_deadline;
                    snap.refreshing = true;
                    s.latest = Some(snap.clone());
                }
                drop(s);
                let _ = self.app.emit_to("main", "capture-state", snap);
                refresh_overlay(&self.app);
                return Ok(());
            }
            if resumed {
                s.pending.clear();
                s.pending_frames = 0;
            }
            let partial_resolved = partial.complete
                && project_partial_board(&analysis.cells, &s.items, &partial_placements).is_some();
            let mut partial_resolved = recovery::reconcile(&mut s, &mut analysis, self.hud.remaining,
                &mut partial_placements, &mut review, partial_resolved);
            // Validate actual covers, never the solver projection (it retires
            // whole items) or a provisional input with unread cells relaxed.
            let observed = if partial_resolved { &analysis.cells } else {
                review.as_ref().map_or(&analysis.cells, |r| &r.cells)
            };
            let verified = analysis.board.is_some()
                && s.recovery.verify_count(observed, self.hud.remaining);
            if analysis.board.is_some() && !verified {
                if let Some(r) = &mut review { r.input = None; }
                partial_resolved = false;
                s.transition = None;
            }
            let (status, message) = assess_observation(
                &mut s, &analysis, &self.hud, &partial_placements,
                partial_resolved, review.as_ref(), (width, height), observed_ms,
            );
            if manual && status != "ready" && status != "error"
                && self.lane.prediction.is_none() && !partial_resolved
                && analysis.board.is_some()
                && self.app.state::<ml_shadow::Shadow>().available()
            {
                // A timed-out prediction isn't a negative answer. Do not
                // turn two unanswered observations into a terminal snapshot.
                s.refresh_deadline_ms = manual_deadline;
            }
            if status == "ready" && measured_badges {
                remember_badges(&mut s, &analysis, &self.hud, (width, height));
                if raw_remaining == Some(45) && tracking.is_none() && calibration.is_none()
                    && self.lane.prediction.as_ref().is_some_and(|p| p["status"] == "confirmed"
                        && p["cells"].as_array().is_some_and(|cells| cells.len()==45
                            && cells.iter().all(|c| c=="unknown")))
                {
                    if let (Some(board), Ok(mut reader)) = (partial_analysis.board, recognizer.try_lock()) {
                        reader.register_opening(&img, layout.board, board);
                    }
                }
            }
            let message = if status != "ready" { message }
                else if self.lane.used_fallback { "原识别器已确认".into() }
                else { "模型已确认".into() };
            let mut review = review.filter(|_| matches!(status, "waiting_item" | "uncertain")
                && s.pending_round.is_none() && s.full_cover_reads == 0
                && !s.remaining.zip(self.hud.remaining).is_some_and(|(old,new)| new > old));
            if let Some(r) = &mut review {
                if s.pending_frames < 2 || !s.confirmed {
                    r.input = None;
                }
            }
            if !s.recovery.notice.is_empty() && !partial_resolved
                && review.as_ref().is_none_or(|r| r.input.is_none()) && s.pending_frames >= 2 {
                s.transition = None;
            }
            let message = if review.is_some() && s.confirmed {
                "模型预览".to_string()
            } else { message };
            let signature = format!("{status}|{}|{message}|{}", s.pending,
                review.as_ref().is_some_and(|r| r.input.is_some()));
            if s.published != signature {
                if s.result.is_some() && status != "uncertain" && status != "waiting_item" {
                    s.transition = overlay_transition::Transition::from_result(&s, now_ms());
                }
                s.published = signature;
                s.revision += 1;
                s.calculating = false;
                s.result = None;
            }
            // A clipped 39 can look exactly like a valid 3 or 9. Retain the
            // observation for diagnosis, but never publish it in the preview
            // unless the paired window also has a matching visible cover count.
            let displayed_remaining = self.hud.remaining.filter(|&n| {
                layout.peer.is_none() || (analysis.present && analysis.board.is_some()
                    && analysis.cells.iter().filter(|s| s.as_str() == "unknown").count() == n as usize)
            });
            let mut snap = CaptureState {
                recovery: Default::default(),
                review,
                session_id: s.id,
                round_epoch: s.round_epoch,
                revision: s.revision,
                status: status.into(),
                message,
                frame_url: s
                    .latest
                    .as_ref()
                    .map_or_else(String::new, |c| c.frame_url.clone()),
                width,
                height,
                content_rect_px: Some(content),
                board: analysis.board.map(Rect::from),
                cells: analysis.cells,
                items: s.items.clone(),
                remaining: displayed_remaining,
                round: self.hud.round.clone(),
                confirmed: s.confirmed,
                update_mode: s.profile.update_mode,
                refreshing: s.refresh_deadline_ms.is_some(),
                captured_at_ms: Some(observed_ms),
                completed_objects: analysis.completed_objects,
                candidate_constraints: analysis.candidate_constraints,
                partial_placements,
                reference_ready: analysis.reference_ready,
                card_fingerprints: analysis.card_fingerprints,
                finish: analysis.finish,
            };
            if snap.can_solve() {
                s.activity.remember(scene);
                s.recovery.remember(&snap, self.hud.counts);
            } else if verified && tracking.is_some() && s.pending_frames >= 2
                && s.pending_round.is_none() && s.full_cover_reads == 0
                && snap.remaining.is_some() && snap.remaining == native_count
                && snap.review.is_none() && snap.status != "error"
            {
                s.recovery.remember_visibility(&snap.cells, snap.remaining);
            }
            snap.recovery = s.recovery.view();
            snap.recovery.filter_exclusions(&snap.items);
            if (layout.peer.is_some() && snap.remaining.is_none())
                || (s.pending_frames >= 2 && !snap.can_solve())
                || s.transition.as_ref().is_some_and(|t| !t.compatible(&s, &snap, now_ms()))
            {
                s.transition = None;
            }
            let stage = match (self.lane.used_fallback, partial_resolved) {
                (false, true) => "model",
                (false, false) => "model_pending",
                (true, true) => "native_fallback",
                (true, false) => "native_pending",
            };
            // Publish the new mask and its revision atomically. JPEG
            // encoding below cannot expose a half-updated session to the
            // presentation heartbeat.
            s.latest = Some(snap.clone());
            (snap, if motion_pending { "motion" } else { stage })
        };
        if register && measured_badges {
            self.registration.remember(&img, &snapshot.0, layout.cards);
        }
        self.publish_snapshot(
            snapshot.0,
            img,
            manual || resumed,
            observed_ms,
            work_started,
            snapshot.1,
        )
    }
    fn capture_closed(&mut self) -> Result<(), NativeError> {
        let state = self.app.state::<AppState>();
        let snap = {
            let mut s = state.session.lock().unwrap();
            if !capture_current(&s, self.id, self.generation, self.hwnd) {
                return Ok(());
            }
            s.capture.failed = true;
            s.capture.pending = false;
            s.resume = ResumeFrame::None;
            invalidate(&mut s);
            s.refresh_deadline_ms = None;
            let revision = s.revision;
            s.latest.as_mut().map(|c| {
                c.revision = revision;
                c.status = "error".into();
                c.message = "捕获窗口已关闭，请重新选择".into();
                c.refreshing = false;
                c.clone()
            })
        };
        if let Some(c) = snap {
            let _ = self.app.emit_to("main", "capture-state", c);
        }
        refresh_overlay(&self.app);
        Ok(())
    }
}

#[cfg(test)]
mod session_tests {
    use super::*;

    #[test]
    fn resume_frame_requires_read_same_round_and_forward_inventory() {
        let earlier = ocr::Hud {
            round: Some("6".into()), remaining: Some(31),
            counts: [Some(1), Some(4), Some(3)],
            ..ocr::Hud::default()
        };
        let mut current = earlier.clone();
        current.remaining = Some(30);
        assert!(resume_observation_is_compatible(&earlier, &current));
        current.counts[1] = Some(3);
        assert!(resume_observation_is_compatible(&earlier, &current));
        for invalid in [
            ocr::Hud { round: Some("7".into()), ..current.clone() },
            ocr::Hud { round: None, ..current.clone() },
            ocr::Hud { remaining: None, ..current.clone() },
            ocr::Hud { remaining: Some(32), ..current.clone() },
            ocr::Hud { counts: [Some(1), None, Some(3)], ..current.clone() },
            ocr::Hud { counts: [Some(1), Some(5), Some(3)], ..current.clone() },
        ] {
            assert!(!resume_observation_is_compatible(&earlier, &invalid));
        }
        assert!(!resume_observation_is_compatible(&ocr::Hud::default(), &current));
    }

    #[test]
    fn ordinary_connection_has_no_resume_and_explicit_path_is_only_bound_once() {
        let state = AppState::default();
        assert!(matches!(take_launch_resume(&state), ResumeFrame::None));
        *state.resume_frame.lock().unwrap() = Some(PathBuf::from("opening.png"));
        assert!(matches!(take_launch_resume(&state), ResumeFrame::File(path) if path == Path::new("opening.png")));
        assert!(matches!(take_launch_resume(&state), ResumeFrame::None));
    }

    #[test]
    fn opening_resume_needs_two_distinct_matching_captures_in_the_same_generation() {
        let mut witness = None;
        let now = Instant::now();
        let seen = CoverResumeMatch { generation: 1, covered: 7, remaining: 3, counts: [1, 2, 3] };
        assert!(!observe_cover_match(&mut witness, seen, now));
        assert!(!observe_cover_match(&mut witness, seen, now));
        let changed = CoverResumeMatch { covered: 11, ..seen };
        assert!(!observe_cover_match(&mut witness, changed, now + Duration::from_millis(1)));
        let rebuilt = CoverResumeMatch { generation: 2, ..changed };
        assert!(!observe_cover_match(&mut witness, rebuilt, now + Duration::from_millis(2)));
        assert!(observe_cover_match(&mut witness, rebuilt, now + Duration::from_millis(3)));
    }

    #[cfg(feature = "capture-fixtures")]
    #[test]
    fn replacing_manual_samples_and_resetting_round_discard_opening_resume() {
        let image = image::load_from_memory(include_bytes!(
            "../tests/fixtures/pc-jp-20261201-fullscreen-initial.png"
        )).unwrap().to_rgba8();
        let seed = vision::OpenCoverSeed::from_initial(
            &image, [0.0, 0.0, 3840.0, 2160.0], Some(45), [Some(4), Some(3), Some(1)],
        ).unwrap();
        let seed = Arc::new(seed);
        let pending = || ResumeFrame::Opening {
            seed: Arc::clone(&seed), round: "1".into(), witness: None,
        };
        let mut session = Session { resume: pending(), ..Session::default() };
        replace_cover_samples(&mut session, vec![CoverSample { rgb: vec![[0; 3]; SAMPLE_SIZE * SAMPLE_SIZE] }]);
        assert!(matches!(session.resume, ResumeFrame::None));
        assert!(!session.recognizer.lock().unwrap().can_install_cover_seed());
        session.resume = pending();
        clear_round(&mut session);
        assert!(matches!(session.resume, ResumeFrame::None));
        assert!(!session.recognizer.lock().unwrap().can_install_cover_seed());
    }

    #[test]
    fn opening_resume_waits_inside_one_manual_refresh_and_drops_rejected_geometry() {
        let mut s = Session::default();
        s.profile.update_mode = UpdateMode::Manual;
        s.refresh_deadline_ms = Some(1000);
        let content = [0.0, 0.0, 3840.0, 2160.0];
        s.geometry.observe_content(Some(content));
        let waiting = cover_resume_snapshot(&mut s, (3840, 2160), 300, Some(content));
        assert!(waiting.refreshing && frame_requested(&s));
        assert_eq!(s.refresh_deadline_ms, Some(1000));
        assert!(waiting.board.is_none() && !waiting.confirmed);
        let rejected = cover_resume_snapshot(&mut s, (3840, 2160), 500, None);
        assert!(!rejected.refreshing && !frame_requested(&s));
        assert_eq!(rejected.content_rect_px, None);
        assert_eq!(s.geometry.content, None);
    }

    #[test]
    fn manual_connection_reads_once_only_when_explicitly_requested() {
        let mut s = Session::default();
        s.profile.update_mode = UpdateMode::Manual;
        let ordinary = manual_connection_snapshot(&mut s, None, 200).unwrap();
        assert_eq!(ordinary.status, "manual");
        assert!(!frame_requested(&s));

        let requested = manual_connection_snapshot(&mut s, Some(true), 300).unwrap();
        assert!(requested.refreshing && frame_requested(&s));
        assert_eq!(s.profile.update_mode, UpdateMode::Manual);
        assert_eq!(s.refresh_deadline_ms, Some(15300));
        assert!(manual_connection_snapshot(&mut s, Some(true), 400).is_none());
        assert_eq!(s.refresh_deadline_ms, Some(15300));
    }

    #[test]
    fn no_frame_timeout_publishes_once_until_native_frames_resume() {
        let mut session = Session::default();
        session.profile.update_mode = UpdateMode::Auto;
        session.last_frame_ms = 1000;
        assert!(missing_frame_snapshot(&mut session, 6000).is_none());
        let first = missing_frame_snapshot(&mut session, 6001).unwrap();
        assert_eq!(first.status, "error");
        let revision = session.revision;
        for now in (6100..10000).step_by(100) {
            assert!(missing_frame_snapshot(&mut session, now).is_none());
        }
        assert_eq!(session.revision, revision);
        // The first native callback/rebind resets this latch and watchdog time.
        session.last_frame_ms = 10000;
        session.no_frame_error_reported = false;
        assert!(missing_frame_snapshot(&mut session, 15000).is_none());
        assert!(missing_frame_snapshot(&mut session, 15001).is_some());
    }

    #[test]
    fn older_solver_payloads_keep_normal_emphasis_by_default() {
        let mut body = serde_json::json!({
            "session_id":1,"round_epoch":2,"revision":3,
            "probabilities":[],"cells":[],"precision":"exact",
            "message":"ready","inferred_placements":[],
        });
        let legacy: OverlayResult = serde_json::from_value(body.clone()).unwrap();
        assert!(!legacy.emphasize_best);
        body["emphasize_best"] = true.into();
        let changed: OverlayResult = serde_json::from_value(body).unwrap();
        assert!(changed.emphasize_best);
        assert_eq!(legacy.revision, changed.revision);
    }

    // Same 10-second static 5-Hz workload, with no capture, OCR, solver or UI.
    // Run optimized: cargo test --release preview_workload_benchmark -- --ignored --nocapture
    #[test]
    #[ignore]
    fn preview_workload_benchmark() {
        let path = std::env::var_os("BA_PERF_IMAGE")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| {
                std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fixtures/vision-ocr-fullscreen-3840.png")
            });
        let img = image::open(&path).unwrap().to_rgba8();
        let legacy_encode = |img: &RgbaImage| {
            let preview = image::DynamicImage::ImageRgba8(img.clone())
                .resize(960, 600, image::imageops::FilterType::Triangle)
                .to_rgb8();
            let mut jpg = vec![];
            JpegEncoder::new_with_quality(&mut jpg, 72)
                .encode_image(&preview)
                .unwrap();
            format!(
                "data:image/jpeg;base64,{}",
                base64::engine::general_purpose::STANDARD.encode(jpg)
            )
        };
        // Warm up both paths and verify that the direct-source resize preserves output.
        assert_eq!(legacy_encode(&img), encode_preview(&img).unwrap());
        let frames = 50_u64;
        let before = Instant::now();
        for _ in 0..frames {
            std::hint::black_box(legacy_encode(&img));
        }
        let before_ms = before.elapsed().as_secs_f64() * 1000.0;
        let key = PreviewKey {
            revision: 1,
            dimensions: img.dimensions(),
            content: None,
            board: None,
            status: "ready".into(),
            message: "ready".into(),
        };
        let after = Instant::now();
        let mut throttle = PreviewThrottle::default();
        let mut encoded = 0;
        for frame in 0..frames {
            let now = frame * FRAME_INTERVAL_MS;
            if throttle.needs_preview(now, &key, false) {
                std::hint::black_box(encode_preview(&img).unwrap());
                throttle.published(now, key.clone());
                encoded += 1;
            }
        }
        let after_ms = after.elapsed().as_secs_f64() * 1000.0;
        assert_eq!(encoded, 10);
        println!(
            "{}",
            serde_json::json!({
                "scope":"preview encoding only; same static 10-second 5-Hz workload",
                "image":path,"frame_size":img.dimensions(),"frames":frames,
                "before_encodes":frames,"after_encodes":encoded,
                "before_ms":before_ms,"after_ms":after_ms,
            })
        );
    }

    fn connected_capture() -> (Session, CaptureTicket) {
        let window = WindowGeometry {
            width: 1960,
            height: 1162,
            dpi: 144,
        };
        let mut s = Session {
            id: 41,
            hwnd: 123,
            round_epoch: 7,
            round: Some("7".into()),
            capture: CaptureLifecycle::new(window, 0),
            ..Session::default()
        };
        assert!(s.capture.installed(1));
        s.geometry.observe_window(window);
        let ticket = CaptureTicket {
            session_id: s.id,
            generation: 1,
            hwnd: s.hwnd,
            window,
        };
        (s, ticket)
    }

    #[test]
    fn native_rebind_preserves_connection_round_references_and_manual_intent() {
        let (mut s, old) = connected_capture();
        begin_manual_refresh(&mut s, 1000).unwrap();
        s.paused = true;
        s.profile.board = Some(Rect {
            x: 0.4,
            y: 0.2,
            width: 0.5,
            height: 0.5,
        });
        let refs = Arc::clone(&s.recognizer);
        let deadline = s.refresh_deadline_ms;
        let revision = s.revision;
        let next_window = WindowGeometry {
            width: 3840,
            height: 2094,
            ..old.window
        };
        assert!(observe_capture_window(&mut s, next_window, 1100));
        let snapshot = geometry_changed(&mut s);
        assert!(!old.current(&s));
        assert_eq!(
            (s.id, s.round_epoch, s.round.as_deref()),
            (41, 7, Some("7"))
        );
        assert!(Arc::ptr_eq(&refs, &s.recognizer));
        assert_eq!(s.refresh_deadline_ms, deadline);
        assert!(s.paused && snapshot.refreshing && s.revision > revision);
        assert_eq!(s.profile.board.unwrap().x, 0.4);
        assert!(s.capture.claim(1399).is_none());
        let (generation, _) = s.capture.claim(1400).unwrap();
        assert!(s.capture.installed(generation));
        assert_eq!(s.refresh_deadline_ms, deadline);
        assert!(s.paused);
    }

    #[test]
    fn retired_callback_and_late_start_cannot_affect_stop_or_new_connection() {
        let (mut s, ticket) = connected_capture();
        assert!(ticket.can_install(&s, false));
        assert!(!ticket.can_install(&s, true), "never overwrite an installed Control");
        s.id += 1;
        s.hwnd = 0;
        assert!(!capture_current(&s, ticket.session_id, ticket.generation, ticket.hwnd));
        assert!(!ticket.can_install(&s, false));
        let replacement = CaptureTicket { session_id: s.id + 1, ..ticket };
        s.id = replacement.session_id;
        s.hwnd = replacement.hwnd;
        s.capture = CaptureLifecycle::new(replacement.window, 2000);
        assert_eq!(s.capture.rebuilding, Some(1));
        release_capture_worker(&mut s, ticket);
        assert_eq!(s.capture.rebuilding, Some(1), "old worker cannot release a new startup");
        assert!(replacement.current(&s));
        assert!(!ticket.current(&s));
        assert!(!ticket.owns_retired_control(replacement.session_id, 0));
    }

    #[test]
    fn resize_during_start_or_join_cannot_install_stale_control() {
        let (mut s, old) = connected_capture();
        s.capture.retire(1000);
        let (generation, window) = s.capture.claim(1300).unwrap();
        let rebuilding = CaptureTicket { generation, window, ..old };
        assert!(rebuilding.owns_retired_control(old.session_id, old.generation));
        assert!(!rebuilding.owns_retired_control(old.session_id, generation));
        let latest_window = WindowGeometry { width: 2560, height: 1520, ..window };
        observe_capture_window(&mut s, latest_window, 1400);
        geometry_changed(&mut s);
        assert!(!rebuilding.can_install(&s, false));
        assert!(s.capture.claim(2000).is_none(), "old join/start still owns the worker");
        release_capture_worker(&mut s, rebuilding);
        let (generation, window) = s.capture.claim(2000).unwrap();
        let newest = CaptureTicket { generation, window, ..old };
        assert!(newest.can_install(&s, false));
        release_capture_worker(&mut s, rebuilding);
        assert_eq!(s.capture.rebuilding, Some(newest.generation));
    }

    #[test]
    fn stale_start_error_does_not_fail_a_later_resize_or_new_connection() {
        let (mut s, old) = connected_capture();
        s.capture.retire(1000);
        let (generation, window) = s.capture.claim(1300).unwrap();
        let ticket = CaptureTicket { generation, window, ..old };
        s.capture.retire(1400);
        assert!(capture_failure(&mut s, ticket, "old start failed", false).is_none());
        assert!(!s.capture.failed);
        assert!(s.capture.claim(1700).is_some());
        s.id += 1;
        let owner = s.capture.rebuilding;
        assert!(capture_failure(&mut s, ticket, "old stop failed", true).is_none());
        assert_eq!(s.capture.rebuilding, owner);
        assert!(!s.capture.failed);
    }

    #[test]
    fn failed_teardown_prevents_reusing_recognizer_with_an_unjoined_callback() {
        let (mut s, old) = connected_capture();
        begin_manual_refresh(&mut s, 1000).unwrap();
        s.capture.retire(1100);
        let (generation, window) = s.capture.claim(1400).unwrap();
        let ticket = CaptureTicket { generation, window, ..old };
        s.capture.retire(1500);
        let failure = capture_failure(&mut s, ticket, "native join failed", true).unwrap();
        assert_eq!(failure.status, "error");
        assert!(failure.message.contains("native join failed"));
        assert!(!failure.refreshing);
        assert!(!frame_requested(&s));
        assert!(s.capture.failed && s.capture.claim(5000).is_none());
    }

    #[test]
    fn first_frames_do_not_rebuild_but_later_surface_size_changes_do() {
        let (mut s, old) = connected_capture();
        assert!(observe_capture_frame(&mut s, 1960, 1162, 1));
        assert!(!observe_capture_frame(&mut s, 1960, 1162, 2));
        assert!(old.current(&s));
        assert!(s.capture.claim(1000).is_none());
        assert!(observe_capture_frame(&mut s, 3840, 2094, 1100));
        geometry_changed(&mut s);
        assert!(!old.current(&s));
        assert!(s.geometry.frame_size.is_none());
        assert!(s.capture.claim(1400).is_some());
        assert!(s.capture.installed(s.capture.generation));
        assert!(observe_capture_frame(&mut s, 3840, 2094, 1401));
        assert!(!s.geometry.frame_stable());
        assert!(!observe_capture_frame(&mut s, 3840, 2094, 1402));
        assert!(s.geometry.frame_stable());
    }

    #[test]
    fn manual_timeout_during_rebind_is_not_resurrected_after_install() {
        let (mut s, _) = connected_capture();
        begin_manual_refresh(&mut s, 1000).unwrap();
        s.capture.retire(1100);
        geometry_changed(&mut s);
        let (generation, _) = s.capture.claim(1400).unwrap();
        assert_eq!(s.refresh_deadline_ms, Some(16000));
        assert!(expire_manual_refresh(&mut s, 16000).is_some());
        assert!(s.capture.installed(generation));
        assert!(s.refresh_deadline_ms.is_none());
        assert!(!frame_requested(&s));
    }

    #[test]
    fn actual_nine_item_inventory_is_valid() {
        let items = vec![
            ItemSpec {
                width: 3,
                height: 2,
                remaining_count: 2,
            },
            ItemSpec {
                width: 3,
                height: 1,
                remaining_count: 5,
            },
            ItemSpec {
                width: 2,
                height: 1,
                remaining_count: 2,
            },
        ];
        assert!(valid_items(&items));
        assert!(!valid_items(&items[..2]));
        assert!(!valid_items(&vec![
            ItemSpec {
                width: u32::MAX,
                height: 1,
                remaining_count: 1
            };
            3
        ]));
    }

    #[test]
    fn dimensions_follow_rotatable_board_geometry() {
        let mut items = vec![
            ItemSpec {
                width: 1,
                height: 1,
                remaining_count: 0
            };
            3
        ];
        for (width, height) in [(5, 1), (1, 5), (9, 1), (1, 9), (5, 5), (9, 5), (5, 9)] {
            items[0] = ItemSpec {
                width,
                height,
                remaining_count: 1,
            };
            assert!(valid_items(&items), "{width}x{height}");
        }
        for (width, height) in [(6, 6), (10, 1), (1, 10), (u32::MAX, 1)] {
            items[0] = ItemSpec {
                width,
                height,
                remaining_count: 1,
            };
            assert!(!valid_items(&items), "{width}x{height}");
            assert!(
                item_reading_error(&items, None, UpdateMode::Manual).contains("无法放入 9×5 棋盘")
            );
        }
    }

    #[test]
    fn unread_counts_do_not_report_a_size_error() {
        let mut items = vec![
            ItemSpec {
                width: 3,
                height: 1,
                remaining_count: 0,
            };
            3
        ];
        items[1].remaining_count = -1;
        items[2].remaining_count = -1;
        assert_eq!(
            item_reading_error(&items, None, UpdateMode::Manual),
            "未读到物品 2、3 的剩余件数，请刷新或校正"
        );
        items[1].width = 0;
        assert!(
            item_reading_error(&items, None, UpdateMode::Manual).contains("未读到物品 2 的尺寸")
        );
        let reasons = [None, Some("识别结果不是有效数字".into()), None];
        assert!(
            item_reading_error(&items, Some(&reasons), UpdateMode::Manual)
                .contains("物品 2 的数量识别失败：识别结果不是有效数字")
        );
        items[1].remaining_count = 1;
        assert!(
            !item_reading_error(&items, Some(&reasons), UpdateMode::Manual)
                .contains("数量识别失败"),
            "a corrected or Finish count must not retain a rejected raw OCR reason"
        );
        items[1].width = 3;
        let blank = [None, None, Some("数量栏没有可读数字".into())];
        assert_eq!(
            item_reading_error(&items, Some(&blank), UpdateMode::Auto),
            "物品 3 的数量识别失败：数量栏没有可读数字，画面变化后自动重试"
        );
    }

    #[test]
    fn item_completion_waits_for_opened_regions_without_guessing_hidden_cells() {
        let mut cells = vec!["unknown".to_owned(); 45];
        for observation in ["item0", "item1", "item2", "uncertain"] {
            cells[8] = observation.into();
            assert!(awaiting_item_completion(&cells, Some(44)));
            assert!(!awaiting_item_completion(&cells, Some(45)), "missing cover must remain a recognition error");
            assert!(!awaiting_item_completion(&cells, None));
        }
        for observation in ["completed", "empty"] {
            cells[8] = observation.into();
            assert!(!awaiting_item_completion(&cells, Some(44)));
        }
    }

    #[test]
    fn partial_projection_retires_each_physical_item_once_without_changing_observations() {
        let mut cells = vec!["unknown".to_owned(); 45];
        cells[0] = "uncertain".into();
        cells[1] = "item0".into();
        cells[9] = "uncertain".into();
        let items = vec![
            ItemSpec {
                width: 2,
                height: 1,
                remaining_count: 2
            };
            3
        ];
        let first = InferredPlacement {
            item_index: 0,
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        let second = InferredPlacement {
            y: 1,
            ..first.clone()
        };
        let (projected, inventory) =
            project_partial_board(&cells, &items, &[first.clone(), first, second]).unwrap();
        assert_eq!(inventory[0].remaining_count, 0);
        assert_eq!(inventory[1].remaining_count, 2);
        for index in [0, 1, 9, 10] {
            assert_eq!(projected[index], "completed");
        }
        assert_eq!(cells[0], "uncertain");
        assert_eq!(cells[10], "unknown");
        assert_eq!(items[0].remaining_count, 2);
        // The subsequent Finish frame has already updated the HUD and raw cells.
        let (finished, inventory) = project_partial_board(&projected, &inventory, &[]).unwrap();
        assert_eq!(finished, projected);
        assert_eq!(inventory[0].remaining_count, 0);
    }

    #[test]
    fn partial_projection_rejects_conflicts_missing_evidence_and_exhausted_counts() {
        let mut cells = vec!["unknown".to_owned(); 45];
        let mut items = vec![
            ItemSpec {
                width: 2,
                height: 1,
                remaining_count: 1
            };
            3
        ];
        let p = InferredPlacement {
            item_index: 0,
            x: 0,
            y: 0,
            width: 2,
            height: 1,
        };
        assert!(project_partial_board(&cells, &items, &[p.clone()]).is_none());
        cells[0] = "uncertain".into();
        assert!(project_partial_board(&cells, &items, &[]).is_none());
        for invalid in ["empty", "completed", "item1"] {
            cells[1] = invalid.into();
            assert!(project_partial_board(&cells, &items, &[p.clone()]).is_none());
        }
        cells[1] = "unknown".into();
        assert!(project_partial_board(&cells, &items, &[p.clone()]).is_some());
        let overlap = InferredPlacement {
            item_index: 1,
            ..p.clone()
        };
        assert!(project_partial_board(&cells, &items, &[p.clone(), overlap]).is_none());
        let outside = InferredPlacement {
            x: usize::MAX,
            ..p.clone()
        };
        assert!(project_partial_board(&cells, &items, &[outside]).is_none());
        items[0].remaining_count = 0;
        assert!(project_partial_board(&cells, &items, &[p]).is_none());
    }

    #[test]
    fn stale_edits_cannot_confirm_or_correct_another_board() {
        let mut session = Session::default();
        session.id = 12;
        session.revision = 4;
        assert!(require_version(&session, 12, 0, 4).is_err());
        session.latest = Some(CaptureState {
            recovery: Default::default(),
            review: None,
            session_id: 12,
            round_epoch: 0,
            revision: 4,
            status: "ready".into(),
            message: String::new(),
            frame_url: String::new(),
            width: 1920,
            height: 1080,
            content_rect_px: Some([0.0, 0.0, 1920.0, 1080.0]),
            board: None,
            cells: vec!["unknown".into(); 45],
            items: session.items.clone(),
            remaining: Some(45),
            round: Some("1".into()),
            confirmed: true,
            update_mode: UpdateMode::Manual,
            refreshing: false,
            captured_at_ms: Some(1000),
            completed_objects: vec![],
            candidate_constraints: vec![],
            partial_placements: vec![],
            reference_ready: [false; 3],
            card_fingerprints: [None, None, None],
            finish: [false; 3],
        });
        assert!(require_version(&session, 12, 0, 4).is_ok());
        assert!(require_version(&session, 12, 1, 4).is_err());
        assert!(require_version(&session, 11, 0, 4).is_err());
        invalidate(&mut session);
        assert!(require_version(&session, 12, 0, 4).is_err());
    }

    #[test]
    fn invalidation_drops_stability_and_previous_probability() {
        let mut session = Session::default();
        session.pending = "board".into();
        session.pending_frames = 8;
        session.published = "ready".into();
        session.result = Some(OverlayResult {
            session_id: 0,
            round_epoch: 0,
            revision: 0,
            probabilities: vec![0.5; 45],
            cells: vec!["unknown".into(); 45],
            precision: "sampled".into(),
            inferred_placements: vec![],
            message: String::new(),
            emphasize_best: false,
        });
        invalidate(&mut session);
        assert_eq!(session.revision, 1);
        assert_eq!(session.pending_frames, 0);
        assert!(
            session.pending.is_empty() && session.published.is_empty() && session.result.is_none()
        );
    }

    #[test]
    fn manual_requests_are_explicit_and_do_not_queue() {
        let mut session = Session::default();
        assert!(!frame_requested(&session));
        let requested = begin_manual_refresh(&mut session, 1000).unwrap();
        assert!(requested.refreshing && frame_requested(&session));
        let revision = session.revision;
        assert!(begin_manual_refresh(&mut session, 1100).is_err());
        assert_eq!(session.revision, revision);
        assert_eq!(session.refresh_deadline_ms, Some(16000));
        // A user edit cancels the request; it must not start background work.
        let edited = settings_changed(&mut session);
        assert_eq!(edited.status, "manual");
        assert!(!edited.refreshing && !frame_requested(&session));
        assert!(require_version(&session, session.id, session.round_epoch, revision).is_err());
    }

    #[test]
    fn resize_invalidates_inflight_results_without_erasing_round_references() {
        let mut session = Session::default();
        session.profile.update_mode = UpdateMode::Auto;
        session.round_epoch = 7;
        changed_snapshot(&mut session, "ready", "棋盘已同步");
        let revision = session.revision;
        let recognizer = Arc::clone(&session.recognizer);
        session.calculating = true;
        let snap = geometry_changed(&mut session);
        assert_eq!(snap.status, "searching");
        assert!(session.revision > revision);
        assert!(require_version(&session, session.id, 7, revision).is_err());
        assert!(!session.calculating);
        assert!(session.result.is_none());
        assert_eq!(session.round_epoch, 7);
        assert!(Arc::ptr_eq(&recognizer, &session.recognizer));
        assert!(snap.board.is_none() && snap.content_rect_px.is_none());
        assert!(!snap.confirmed && snap.remaining.is_none());
        assert!(snap.cells.iter().all(|c| c == "uncertain"));
    }

    #[test]
    fn resize_does_not_request_idle_manual_work_or_cancel_an_explicit_refresh() {
        let mut session = Session::default();
        changed_snapshot(&mut session, "ready", "手动快照");
        let snap = geometry_changed(&mut session);
        assert_eq!(snap.status, "manual");
        assert!(!frame_requested(&session));
        begin_manual_refresh(&mut session, 1000).unwrap();
        let deadline = session.refresh_deadline_ms;
        let snap = geometry_changed(&mut session);
        assert_eq!(snap.status, "searching");
        assert!(snap.refreshing && frame_requested(&session));
        assert_eq!(session.refresh_deadline_ms, deadline);
        // The explicit request also covers a Worker currently solving it.
        session.refresh_deadline_ms = None;
        session.calculating = true;
        let snap = geometry_changed(&mut session);
        assert!(snap.refreshing && frame_requested(&session));
        assert_eq!(session.refresh_deadline_ms, deadline);
    }

    #[test]
    fn resize_preserves_the_paused_state_and_resume_action() {
        let mut session = Session::default();
        session.profile.update_mode = UpdateMode::Auto;
        session.paused = true;
        let snap = geometry_changed(&mut session);
        assert_eq!(snap.status, "paused");
        assert!(session.paused);
        assert!(!snap.refreshing);
    }

    #[test]
    fn manual_timeout_finishes_even_without_capture_frames() {
        let mut session = Session::default();
        begin_manual_refresh(&mut session, 1000).unwrap();
        assert!(expire_manual_refresh(&mut session, 15999).is_none());
        let snapshot = expire_manual_refresh(&mut session, 16000).unwrap();
        assert_eq!(snapshot.status, "error");
        assert!(!snapshot.refreshing && !frame_requested(&session));
        assert!(expire_manual_refresh(&mut session, 17000).is_none());
        assert!(begin_manual_refresh(&mut session, 17001).is_ok());
    }

    #[test]
    fn in_game_refresh_is_available_after_uncertainty_and_timeout() {
        let mut session = Session::default();
        session.hwnd = 123;
        changed_snapshot(&mut session, "uncertain", "需要校正");
        assert!(refresh_control_state(&session).enabled);
        assert!(refresh_control_state(&session).attention);
        changed_snapshot(&mut session, "waiting_item", "等待物品翻完");
        assert!(refresh_control_state(&session).enabled);
        assert!(refresh_control_state(&session).attention);
        session.calculating = true;
        assert!(!refresh_control_state(&session).enabled);
        assert!(begin_manual_refresh(&mut session, 999).is_err());
        session.calculating = false;
        begin_manual_refresh(&mut session, 1000).unwrap();
        let pending = refresh_control_state(&session);
        assert!(pending.refreshing && !pending.enabled);
        assert!(!pending.attention);
        assert_eq!(pending.revision, session.revision);
        expire_manual_refresh(&mut session, 16000).unwrap();
        assert!(refresh_control_state(&session).enabled);
        let request = begin_manual_refresh(&mut session, 17000).unwrap();
        let failed = changed_snapshot(&mut session, "error", "识别超时，请重试或校正");
        assert!(!failed.refreshing && !frame_requested(&session));
        assert!(refresh_control_state(&session).enabled);
        assert!(require_version(&session, request.session_id, request.round_epoch, request.revision).is_err(),
            "an expired OCR request cannot publish over the failure or next refresh");
        let retry = begin_manual_refresh(&mut session, 17010).unwrap();
        assert!(retry.refreshing && retry.revision > failed.revision);
        changed_snapshot(&mut session, "uncertain", "未读到物品 3 的剩余件数，请刷新或校正");
        assert!(refresh_control_state(&session).enabled);
        session.profile.update_mode = UpdateMode::Auto;
        assert!(!refresh_control_state(&session).enabled);
        session.profile.update_mode = UpdateMode::Manual;
        session.hwnd = 0;
        assert!(!refresh_control_state(&session).enabled);
    }

    #[test]
    fn refresh_button_is_beside_grid_and_inside_window_across_scales() {
        let board = Rect {
            x: 0.473,
            y: 0.303,
            width: 0.485,
            height: 0.454,
        };
        for (width, height, side, gap) in [
            (1924, 1142, 40, 10),
            (2560, 1440, 60, 15),
            (960, 570, 40, 10),
        ] {
            let (x, y) = refresh_button_offset(width, height, Some(board), side, gap);
            assert!(x >= 0 && y >= 0 && x + side <= width && y + side <= height);
            assert!(x + side <= (board.x * width as f64).round() as i32 - gap);
        }
        let (x, y) = refresh_button_offset(960, 570, None, 40, 10);
        assert!(x >= 0 && y >= 0 && x + 40 <= 960 && y + 40 <= 570);
        assert_eq!(refresh_button_offset(20, 20, None, 40, 10), (0, 0));
    }

    #[test]
    fn saved_mode_is_explicit_and_legacy_profile_defaults_to_manual() {
        let legacy: Profile = serde_json::from_str(r#"{"items":[],"board":null}"#).unwrap();
        assert_eq!(legacy.update_mode, UpdateMode::Manual);
        let mut session = Session::default();
        session.profile.update_mode = UpdateMode::Auto;
        assert!(frame_requested(&session));
        assert!(begin_manual_refresh(&mut session, 1).is_err());
        let saved = serde_json::to_string(&session.profile).unwrap();
        let restored: Profile = serde_json::from_str(&saved).unwrap();
        assert_eq!(restored.update_mode, UpdateMode::Auto);
        session.profile.update_mode = UpdateMode::Manual;
        settings_changed(&mut session);
        assert!(!frame_requested(&session));
    }

    #[test]
    fn legacy_initial_totals_never_become_remaining_counts() {
        let old =
            r#"{"items":[{"width":3,"height":2,"count":2}],"board":null,"update_mode":"auto"}"#;
        let profile: Profile = serde_json::from_str(old).unwrap();
        assert_eq!(profile.update_mode, UpdateMode::Auto);
        assert!(!serde_json::to_string(&profile).unwrap().contains("items"));
        assert!(!valid_items(&unread_items()));
    }

    #[test]
    fn remaining_counts_are_read_even_mid_round_and_finish_is_zero() {
        let mut s = Session::default();
        s.remaining = Some(13);
        update_card_items(
            &mut s,
            &[[3, 2], [3, 1], [2, 1]],
            [None, Some(1), Some(1)],
            [true, false, false],
        );
        assert!(s.confirmed);
        assert_eq!(
            s.items
                .iter()
                .map(|i| i.remaining_count)
                .collect::<Vec<_>>(),
            vec![0, 1, 1]
        );
        update_card_items(
            &mut s,
            &[[3, 2], [3, 1], [2, 1]],
            [None, None, Some(1)],
            [true, false, false],
        );
        assert!(!s.confirmed);
        assert_eq!(s.items[1].remaining_count, -1);
        update_card_items(
            &mut s,
            &[[3, 2], [3, 1], [2, 1]],
            [None, Some(8), Some(1)],
            [true, false, false],
        );
        assert!(!s.confirmed, "out-of-range counts must not be clamped");
    }

    #[test]
    fn confirmed_finish_retires_a_pinned_card_count() {
        let mut s = Session::default();
        let shapes = [[3, 2], [3, 1], [2, 1]];
        update_card_items(
            &mut s,
            &shapes,
            [Some(0), None, Some(1)],
            [true, false, false],
        );
        let mut corrected = s.items.clone();
        corrected[1].remaining_count = 1;
        recovery::edit_cards(&mut s, &corrected);
        update_card_items(
            &mut s,
            &shapes,
            [Some(0), None, Some(1)],
            [true, false, false],
        );
        assert!(s.confirmed && s.recovery.count_edited(1));
        update_card_items(
            &mut s,
            &shapes,
            [Some(0), Some(0), Some(1)],
            [true, true, false],
        );
        let mut snap = changed_snapshot(&mut s, "ready", "ok");
        snap.finish = [true, true, false];
        s.recovery.remember(&snap, [Some(0), Some(0), Some(1)]);
        assert!(!s.recovery.card_edits());
        assert_eq!(s.items[1].remaining_count, 0);
    }

    #[test]
    fn manual_cover_selection_freezes_pixels_and_rejects_stale_tokens() {
        let mut s = Session::default();
        s.id = 7;
        s.hwnd = 42;
        s.profile.update_mode = UpdateMode::Auto;
        let samples: Vec<_> = (0..45)
            .map(|i| CoverSample {
                rgb: vec![[i, 10, 20]; SAMPLE_SIZE * SAMPLE_SIZE],
            })
            .collect();
        s.cover_candidates = Some(CoverCandidates {
            token: 17,
            session_id: s.id,
            generation: s.capture.generation,
            round_epoch: s.round_epoch,
            samples: samples.clone(),
        });
        assert!(frame_requested(&s));
        let selection = freeze_cover_selection(&mut s).unwrap();
        assert!(!frame_requested(&s));
        assert_eq!(selection.images.len(), 45);
        assert!(selection
            .images
            .iter()
            .all(|image| image.starts_with("data:image/png;base64,")));
        s.cover_candidates.as_mut().unwrap().samples[3]
            .rgb
            .fill([255, 0, 0]);
        assert_eq!(
            selected_cover_samples(&s, selection.token, &[3, 3, 8]).unwrap(),
            vec![samples[3].clone(), samples[8].clone()]
        );
        assert!(selected_cover_samples(&s, selection.token, &[]).is_err());
        assert!(selected_cover_samples(&s, selection.token, &[45]).is_err());
        assert!(selected_cover_samples(&s, selection.token + 1, &[3]).is_err());
        s.capture.generation += 1;
        geometry_changed(&mut s);
        assert_eq!(
            selected_cover_samples(&s, selection.token, &[3]).unwrap(),
            vec![samples[3].clone()]
        );
        s.round_epoch += 1;
        assert!(selected_cover_samples(&s, selection.token, &[3]).is_err());
        s.round_epoch -= 1;
        s.id += 1;
        assert!(selected_cover_samples(&s, selection.token, &[3]).is_err());
        assert!(s.cover_samples.is_empty());
    }

    #[test]
    fn round_reset_preserves_player_samples_and_invalidates_selection() {
        let mut frame = image::load_from_memory(include_bytes!("../tests/fixtures/vision-initial.png"))
            .unwrap().to_rgba8();
        for y in 346..866 { for x in 910..1846 { frame.put_pixel(x, y, image::Rgba([30, 15, 160, 255])); } }
        let samples = vision::sample_cover_candidates(&frame, None, None).unwrap();
        let mut s = Session::default();
        replace_cover_samples(&mut s, vec![samples[0].clone()]);
        clear_round(&mut s);
        assert_eq!(s.cover_samples, vec![samples[0].clone()]);
        assert!(s.cover_selection.is_none() && s.cover_candidates.is_none());
        let analysis = s.recognizer.lock().unwrap().analyze(&frame, None, Some(45));
        assert!(analysis.present, "{}", analysis.message);
        assert!(analysis.cells.iter().all(|c| c == "unknown"));
    }

    #[test]
    fn changed_initial_covers_reset_the_round_when_round_ocr_is_missing() {
        let frame = image::load_from_memory(include_bytes!("../tests/fixtures/vision-initial.png"))
            .unwrap().to_rgba8();
        let mut s = Session::default();
        for _ in 0..2 {
            assert!(s.recognizer.lock().unwrap().analyze(&frame, None, Some(45)).present);
        }
        s.seen_opened = true;
        s.remaining = Some(44);
        let old_recognizer = Arc::clone(&s.recognizer);
        let mut next = frame.clone();
        for y in 346..866 {
            for x in 910..1846 {
                let p = next.get_pixel_mut(x, y);
                for channel in 0..3 {
                    p[channel] = 255 - p[channel];
                }
            }
        }
        for expected_reset in [false, true] {
            observe_round(&mut s, None);
            let analysis = old_recognizer.lock().unwrap().analyze(&next, None, Some(45));
            assert!(analysis.fresh_initial_grid);
            assert!(!full_cover_observed(&analysis, None));
            assert!(!full_cover_observed(&analysis, Some(44)));
            assert_eq!(observe_full_cover(&mut s, full_cover_observed(&analysis, Some(45))), expected_reset);
        }
        assert_eq!(s.round_epoch, 1);
        assert!(!Arc::ptr_eq(&old_recognizer, &s.recognizer));
        assert!(!s.seen_opened);
        assert_eq!(s.remaining, None);
    }

    #[test]
    fn selection_keeps_grid_but_reveal_round_and_motion_invalidate_it() {
        let hud = ocr::Hud { remaining: Some(39), round: Some("7".into()),
            counts: [Some(2); 3], ..Default::default() };
        assert!(same_play(&hud, &hud));
        assert!(!same_play(&hud, &ocr::Hud { remaining: Some(38), ..hud.clone() }));
        assert!(!same_play(&hud, &ocr::Hud { round: Some("8".into()), ..hud.clone() }));
        assert!(!same_play(&hud, &ocr::Hud { counts: [Some(1); 3], ..hud.clone() }));
        let grid = Rect::from([0.475, 0.309617, 0.48364, 0.449432]);
        let mut fit = [grid.x, 0.309741, grid.width, 0.449618];
        assert_eq!(stable_grid(grid, fit, (1284, 767)), grid.array());
        fit[3] += 1. / 767.;
        assert_eq!(stable_grid(grid, fit, (1284, 767)), fit);
    }

    #[test]
    fn badge_reuse_requires_the_same_round_art_and_other_slots_after_resize() {
        let frame = image::load_from_memory(include_bytes!("../tests/fixtures/vision-initial.png"))
            .unwrap().to_rgba8();
        let mut s = Session::default();
        let hud = ocr::Hud { round: Some("7".into()), remaining: Some(44), ..Default::default() };
        observe_round(&mut s, hud.round.clone());
        s.remaining = Some(45);
        let board = s.recognizer.lock().unwrap().analyze(&frame, None, Some(45));
        assert!(board.present && board.reference_ready == [true; 3]);
        remember_badges(&mut s, &board, &hud, frame.dimensions());
        let mut missing = board.clone();
        missing.shapes[2] = [0, 0];
        let resized = (3840, 2160);
        let read = |s: &Session, raw: &vision::Analysis, size| {
            let mut observation = raw.clone();
            reuse_round_badge(s, &mut observation, &hud, size);
            observation.shapes[2]
        };
        assert_eq!(read(&s, &missing, frame.dimensions()), [0, 0]);
        assert_eq!(read(&s, &missing, resized), board.shapes[2]);
        let mut changed = missing.clone();
        changed.shapes[0] = [1, 2];
        assert_eq!(read(&s, &changed, resized), [0, 0]);
        changed = missing.clone();
        changed.card_fingerprints[2] = None;
        assert_eq!(read(&s, &changed, resized), [0, 0]);
        let mut measured = missing.clone();
        measured.shapes[2] = [1, 1];
        assert_eq!(read(&s, &measured, resized), [1, 1]);
        observe_round(&mut s, Some("8".into()));
        assert_eq!(read(&s, &missing, resized), [0, 0]);
        observe_round(&mut s, Some("8".into()));
        assert!(s.round_badges.is_none());
    }

    #[test]
    fn review_reserves_each_violet_box_once_without_changing_the_observation() {
        let mut s = Session::default();
        let mut snap = changed_snapshot(&mut s, "waiting_item", "模型预览");
        snap.board = Some(Rect::from([0.47, 0.26, 0.48, 0.48]));
        snap.items = vec![ItemSpec { width: 2, height: 2, remaining_count: 1 }; 3];
        let mut cells = vec!["unknown"; 45];
        cells[0] = "fragment";
        cells[4] = "fragment";
        cells[20] = "blocked";
        let pred = serde_json::json!({
            "cells":cells,"reason":"blocked","placements":[],
            "preview":{"unread":[20],"rejected":[4],"placed":[[0,0,0,2,2]],"tentative":[[1,4,0,2,2],[1,4,0,2,2]]}
        });
        snap.review = BoardReview::from_model(&pred, &snap.items, Some(42));
        let (projected, inventory) = snap.projection().unwrap();
        assert_eq!(projected[0], "completed");
        for i in [4, 5, 13, 14] { assert_eq!(projected[i], "completed"); }
        assert_eq!(projected[20], "unknown");
        assert_eq!(inventory[0].remaining_count, 0);
        assert_eq!(inventory[1].remaining_count, 0);
        assert_eq!(snap.items[1].remaining_count, 1);
        assert_eq!(snap.review.as_ref().unwrap().cells[5], "unknown");
        assert!(snap.provisional());
        assert!(!ml_shadow::needs_fallback(snap.review.as_ref()));
        s.latest = Some(snap.clone());
        let shown = overlay_payload(&s).unwrap();
        assert!(shown.probabilities.is_empty());
        assert_eq!(shown.inferred_placements.len(), 2);
        let review = shown.review.unwrap();
        assert_eq!(review.tentative[0].x, 4);
        assert_eq!(review.unread, [20]);
        assert_eq!(review.rejected, [4]);
        snap.review = BoardReview::from_model(&pred, &snap.items, Some(41));
        assert!(!snap.can_solve());
        assert!(ml_shadow::needs_fallback(snap.review.as_ref()));
        assert!(ml_shadow::needs_fallback(None));
        s.latest = Some(snap);
        assert!(overlay_payload(&s).is_some());
        clear_round(&mut s);
        assert!(overlay_payload(&s).is_none());
    }

    #[test]
    fn round_reset_needs_two_reads_and_clears_round_scoped_state() {
        let mut s = Session::default();
        observe_round(&mut s, Some("1".into()));
        let mut corrected = s.items.clone();
        corrected[0].remaining_count = 1;
        recovery::edit_cards(&mut s, &corrected);
        assert!(s.recovery.card_edits());
        observe_round(&mut s, Some("2".into()));
        assert_eq!(s.round_epoch, 0);
        observe_round(&mut s, Some("2".into()));
        assert_eq!(s.round_epoch, 1);
        assert!(!s.recovery.card_edits() && s.latest.is_none());
        observe_round(&mut s, Some("2".into()));
        assert_eq!(s.round_epoch, 1);
        s.seen_opened = true;
        assert!(!observe_full_cover(&mut s, true));
        assert!(observe_full_cover(&mut s, true));
        assert_eq!(s.round_epoch, 2);
        for _ in 0..10 {
            assert!(!observe_full_cover(&mut s, true));
        }
        assert_eq!(s.round_epoch, 2);
    }

    #[test]
    fn inconsistent_finish_and_missing_count_suspend_until_two_matching_frames() {
        let frame = image::open("tests/fixtures/vision-phones-completed.png")
            .unwrap()
            .into_rgba8();
        let mut s = Session::default();
        let ok = ocr::Hud {
            remaining: Some(13),
            round: Some("1".into()),
            counts: [Some(0), Some(1), Some(1)],
            ..Default::default()
        };
        let board = s.recognizer.lock().unwrap().analyze_completed_snapshot(
            &frame,
            None,
            ok.remaining,
            ok.counts,
        );
        assert!(board.present && board.finish[0]);
        let observe = |s: &mut Session, hud: &ocr::Hud| {
            update_card_items(s, &board.shapes, hud.counts, board.finish);
            assess_observation(s, &board, hud, &[], true, None, frame.dimensions(), now_ms()).0
        };
        let mut conflict = ok.clone();
        conflict.counts[0] = Some(1);
        s.profile.update_mode = UpdateMode::Auto;
        assert_eq!(observe(&mut s, &conflict), "uncertain");
        assert_eq!(observe(&mut s, &conflict), "uncertain");
        assert_eq!(observe(&mut s, &ok), "searching");
        assert_eq!(observe(&mut s, &ok), "ready");
        s.profile.update_mode = UpdateMode::Manual;
        begin_manual_refresh(&mut s, now_ms()).unwrap();
        let mut missing = ok.clone();
        missing.counts[1] = None;
        assert_eq!(observe(&mut s, &missing), "uncertain");
        assert!(s.refresh_deadline_ms.is_some());
        missing.counts = [None, Some(1), Some(1)]; // actual Finish is sufficient
        assert_eq!(observe(&mut s, &missing), "searching");
        assert_eq!(observe(&mut s, &missing), "ready");
        assert!(s.refresh_deadline_ms.is_none());
    }

    #[test]
    fn auto_skip_cannot_confirm_itself_or_outlive_an_edit_or_pending_round() {
        let (mut session, _) = connected_capture();
        session.profile.update_mode = UpdateMode::Auto;
        let mut snap = changed_snapshot(&mut session, "ready", "棋盘已同步");
        for _ in 0..2 {
            session.geometry.observe_frame(1280, 720);
            session
                .geometry
                .observe_content(Some([0., 0., 1280., 720.]));
        }
        session.pending_frames = 1;
        assert!(!stable_inputs(&session, &snap, "observation"));
        session.pending_frames = 2;
        assert!(stable_inputs(&session, &snap, "observation"));
        session.pending_round = Some("8".to_owned());
        assert!(!stable_inputs(&session, &snap, "observation"));
        session.pending_round = None;
        snap.status = "searching".into();
        assert!(!stable_inputs(&session, &snap, "observation"));
        session.checking_pixels = true;
        invalidate(&mut session);
        assert!(!session.checking_pixels && session.pending_frames == 0);
    }
}

fn inspect_frame(path: &str, inspection: &mut Session, reader: &mut ocr::Reader) {
    let img = image::open(path).expect("image").into_rgba8();
    let started = Instant::now();
    // Inspect the same measured board and tray as the live reader. This CLI
    // supplies raw observations to the offline model, not a model prediction.
    let layout = inspection.recognizer.lock().unwrap()
        .locate_with_readers(&img, ocr::printed_remaining, ocr::paired_fraction);
    let content = layout.map(|r| r.board);
    let cards = layout.map(|r| r.cards);
    let located = Instant::now();
    let hud = layout.map(|r| reader.read_layout(&img, r, None)).unwrap_or_default();
    let timer = Instant::now();
    observe_round(inspection, hud.round.clone());
    let recognizer = Arc::clone(&inspection.recognizer);
    let mut recognizer = recognizer.lock().unwrap();
    let mut a = if let Some(r) = layout {
        recognizer.analyze_layout(&img, r, None, hud.remaining, hud.counts, None)
    } else {
        recognizer.missing_content()
    };
    let measured_badges = a.shapes.iter().all(|sh| !sh.contains(&0));
    reuse_round_badge(inspection, &mut a, &hud, img.dimensions());
    update_card_items(inspection, &a.shapes, hud.counts, a.finish);
    let partial_counts = std::array::from_fn(|i| {
        inspection
            .items
            .get(i)
            .and_then(|item| u32::try_from(item.remaining_count).ok())
    });
    let observed = Instant::now();
    let partial = recognizer.resolve_partial(&img, &a, cards, partial_counts);
    let placements: Vec<InferredPlacement> = partial
        .placements
        .iter()
        .map(|p| InferredPlacement {
            item_index: p.item_index,
            x: p.x,
            y: p.y,
            width: p.width,
            height: p.height,
        })
        .collect();
    let projection = partial
        .complete
        .then(|| project_partial_board(&a.cells, &inspection.items, &placements))
        .flatten();
    let status = if observe_full_cover(inspection, full_cover_observed(&a, hud.remaining)) {
        "searching"
    } else if hud.error.is_some() {
        "error"
    } else {
        assess_observation(inspection, &a, &hud, &placements, projection.is_some(), None, img.dimensions(), now_ms()).0
    };
    if status == "ready" && measured_badges {
        remember_badges(inspection, &a, &hud, img.dimensions());
    }
    let completed = Instant::now();
    let ms = |a: Instant, b: Instant| b.duration_since(a).as_secs_f64() * 1000.;
    let timings = serde_json::json!({
        "locate":ms(started, located), "hud":ms(located, timer),
        "board":ms(timer, observed), "partial_and_validation":ms(observed, completed),
        "total":ms(started, completed)
    });
    println!(
        "{}",
        serde_json::json!({"status":status,"confirmed":inspection.confirmed,"items":inspection.items,
            "frame_size":img.dimensions(),"content_rect_px":content,"remaining":hud.remaining,
            "card_canvas":cards,"verify_remaining":hud.remaining_ocr,
            "round":hud.round,"counts":hud.counts,"count_errors":hud.count_errors,
            "ocr_error":hud.error,"round_error":hud.round_error,"ocr_calls":hud.ocr_calls,
            "board":a.board,"cells":a.cells,"shapes":a.shapes,"present":a.present,"message":a.message,
            "completed_objects":a.completed_objects,"candidate_constraints":a.candidate_constraints,
            "reference_ready":a.reference_ready,"card_fingerprints":a.card_fingerprints,"finish":a.finish,
            "timings_ms":timings,"analysis_ms":completed.duration_since(timer).as_millis(),
            "reused_covers":recognizer.reused_covers,
            "partial_placements":placements,"partial_complete":partial.complete,"partial_message":partial.message,
            "solver_projection":projection.map(|(cells,items)|serde_json::json!({"cells":cells,"items":items,"candidate_constraints":[]}))})
    );
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if matches!(args.get(1).map(String::as_str), Some("--inspect-image" | "--inspect-sequence")) {
        if args.len() < 3 {
            eprintln!("{} requires at least one image path", args[1]);
            std::process::exit(2);
        }
        let paths = if args[1] == "--inspect-image" { &args[2..3] } else { &args[2..] };
        unsafe {
            let _ = windows::Win32::System::Com::CoInitializeEx(
                None, windows::Win32::System::Com::COINIT_MULTITHREADED,
            );
        }
        let mut inspection = Session::default();
        inspection.profile.update_mode = UpdateMode::Auto;
        let mut reader = ocr::Reader::default();
        for path in paths {
            inspect_frame(path, &mut inspection, &mut reader);
        }
        return;
    }
    let state = AppState::default();
    *state.resume_frame.lock().unwrap() = args.iter().position(|arg| arg == "--resume-frame")
        .and_then(|index| args.get(index + 1)).map(std::path::PathBuf::from);
    let builder = tauri::Builder::default()
        .register_uri_scheme_protocol("ba-preview", preview::serve);
    // WebView2 can invoke ml_status while Tauri is still creating the other
    // windows, before setup runs. Register the loading state ahead of them.
    let builder = builder.manage(ml_shadow::Shadow::new());
    builder
        .manage(state)
        .invoke_handler(tauri::generate_handler![
            ml_shadow::ml_status,
            ml_shadow::set_gpu_acceleration,
            launch_target::take_launch_target,
            list_windows,
            start_capture,
            stop_capture,
            set_paused,
            set_update_mode,
            refresh_capture,
            set_overlay_visible,
            clear_overlay,
            solver_started,
            calibrate,
            confirm_items,
            recovery::recovery_action,
            ml_shadow::model_startup_status,
            ml_shadow::restart_model,
            reset_round,
            get_cover_reference,
            begin_cover_selection,
            save_cover_selection,
            cancel_cover_selection,
            clear_cover_reference,
            render_overlay,
            overlay_painted,
            solver_failed
        ])
        .setup(|app| {
            if app.config().identifier != "local.ba.treasure.overlay" {
                return Err("模型版本与配置目录不匹配，请通过模型打包脚本重新构建".into());
            }
            app.state::<ml_shadow::Shadow>().start(app.handle());
            let overlay = app.get_webview_window("overlay").unwrap();
            overlay.set_ignore_cursor_events(true)?;
            for label in ["overlay", "refresh"] {
                let window = app.get_webview_window(label).unwrap();
                window.set_content_protected(label == "refresh")?;
                window.set_focusable(false)?;
                unsafe {
                    let hwnd = HWND(window.hwnd()?.0);
                    let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
                    // libobs skips tool windows even when capture protection is off.
                    let flags = ex | WS_EX_NOACTIVATE.0 as isize;
                    let tool = WS_EX_TOOLWINDOW.0 as isize;
                    if label == "overlay" {
                        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, flags & !(tool | WS_EX_APPWINDOW.0 as isize));
                        let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
                    } else {
                        SetWindowLongPtrW(hwnd, GWL_EXSTYLE, flags | tool);
                    }
                }
            }
            let handle = app.handle().clone();
            std::thread::spawn(move || loop {
                std::thread::sleep(Duration::from_millis(100));
                let state = handle.state::<AppState>();
                if state.quitting.load(Ordering::Relaxed) {
                    break;
                }
                handle.state::<ml_shadow::Shadow>().monitor(&handle);
                let update = {
                    let mut s = state.session.lock().unwrap();
                    let hwnd = s.hwnd;
                    if s.hwnd == 0 {
                        None
                    } else if s.capture.failed {
                        None
                    } else if !window_minimized(hwnd)
                        && observe_capture_window(&mut s, window_geometry(hwnd), now_ms())
                    {
                        // Pixel work may be blocked in OCR. Window metadata is
                        // enough to retire its version and hide the old overlay.
                        Some(geometry_changed(&mut s))
                    } else if let Some(snapshot) = expire_manual_refresh(&mut s, now_ms()) {
                        Some(snapshot)
                    } else if s.capture.pending || s.capture.rebuilding.is_some() {
                        // Rebinding has its own terminal errors. Keep the
                        // refresh deadline watchdog alive while native join runs.
                        None
                    } else if s.profile.update_mode == UpdateMode::Manual {
                        // Focus/minimize only changes visibility of a manual snapshot.
                        // Returning to the game must never start a new calculation.
                        None
                    } else if let Some(snap) = missing_frame_snapshot(&mut s, now_ms()) {
                        Some(snap)
                    } else if (!foreground(s.hwnd)
                        || now_ms().saturating_sub(s.last_frame_ms) > FRAME_STALE_MS)
                        && s.refresh_deadline_ms.is_none()
                        && s.latest.as_ref().is_some_and(|c| c.status == "ready" ||
                            (c.status != "away" && c.review.is_some()))
                    {
                        invalidate(&mut s);
                        let revision = s.revision;
                        s.latest.as_mut().map(|c| {
                            c.revision = revision;
                            c.status = "away".into();
                            c.message = "游戏失焦或画面暂未更新".into();
                            c.clone()
                        })
                    } else {
                        None
                    }
                };
                if let Some(c) = update {
                    let _ = handle.emit_to("main", "capture-state", c);
                }
                schedule_capture_rebuild(&handle);
                manual_frame::sample_if_idle(&handle);
                refresh_overlay(&handle);
            });
            Ok(())
        })
        .on_window_event(|w, e| {
            if w.label() == "main" && matches!(e, tauri::WindowEvent::CloseRequested { .. }) {
                if let tauri::WindowEvent::CloseRequested { api, .. } = e {
                    api.prevent_close();
                }
                if w.app_handle().state::<AppState>().quitting.swap(true, Ordering::Relaxed) {
                    return;
                }
                end_capture(w.app_handle());
                let handle = w.app_handle().clone();
                std::thread::spawn(move || {
                    handle.state::<ml_shadow::Shadow>().finish();
                    handle.exit(0);
                });
            }
        })
        .run(tauri::generate_context!())
        .expect("BA desktop runtime failed");
}
