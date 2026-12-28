//! The game and OBS sources share the same client area, not the outer frame.
//! Put the board at its true position inside a transparent client-sized surface.
use super::{frame_bounds, Rect};
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Gdi::ClientToScreen,
    UI::WindowsAndMessaging::GetClientRect,
};

pub(super) struct Canvas {
    pub position: (i32, i32),
    pub size: (u32, u32),
    pub board: Rect,
}

pub(super) fn canvas(hwnd: i64, board: Rect) -> Option<Canvas> {
    let window = HWND(hwnd as *mut _);
    let mut origin = POINT::default();
    let mut client = RECT::default();
    unsafe {
        GetClientRect(window, &mut client).ok()?;
        if !ClientToScreen(window, &mut origin).as_bool() {
            return None;
        }
    }
    project(frame_bounds(hwnd), origin, client, board)
}

fn project(frame: RECT, origin: POINT, client: RECT, board: Rect) -> Option<Canvas> {
    let (fw, fh) = (frame.right - frame.left, frame.bottom - frame.top);
    // OBS crops the client to the visible DWM frame, including for maximized windows.
    let left = origin.x.max(frame.left);
    let top = origin.y.max(frame.top);
    let w = (client.right - client.left).min(frame.right - left);
    let h = (client.bottom - client.top).min(frame.bottom - top);
    if w <= 0 || h <= 0 {
        return None;
    }
    let rel = Rect {
        x: (f64::from(frame.left - left) + board.x * f64::from(fw)) / f64::from(w),
        y: (f64::from(frame.top - top) + board.y * f64::from(fh)) / f64::from(h),
        width: board.width * f64::from(fw) / f64::from(w),
        height: board.height * f64::from(fh) / f64::from(h),
    };
    Some(Canvas {
        position: (left, top),
        size: (w as u32, h as u32),
        board: rel,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_alignment_survives_decorations_and_negative_screen_positions() {
        let frame = RECT { left: -1302, top: 15, right: -18, bottom: 782 };
        let origin = POINT { x: -1300, y: 60 };
        let client = RECT { left: 0, top: 0, right: 1280, bottom: 720 };
        let board = Rect { x: 602.0/1284.0, y: 245.0/767.0, width: 540.0/1284.0, height: 300.0/767.0 };
        let result = project(frame, origin, client, board).unwrap();
        assert_eq!(result.position, (-1300, 60));
        assert_eq!(result.size, (1280, 720));
        let b = result.board;
        assert_eq!([(b.x*1280.).round(), (b.y*720.).round(), (b.width*1280.).round(), (b.height*720.).round()],
                   [600., 200., 540., 300.]);
        assert!(project(frame, origin, RECT::default(), board).is_none());
    }

    #[test]
    fn oversized_client_is_clipped_like_the_game_source() {
        let frame = RECT { left: 0, top: 0, right: 1920, bottom: 1080 };
        let client = RECT { left: 0, top: 0, right: 1936, bottom: 1096 };
        let board = Rect { x: 0.47, y: 0.30, width: 0.4, height: 0.38 };
        let result = project(frame, POINT { x: -8, y: -8 }, client, board).unwrap();
        assert_eq!(result.position, (0, 0));
        assert_eq!(result.size, (1920, 1080));
        assert_eq!(result.board.x, board.x);
    }

    #[test]
    fn borderless_sizes_do_not_change_the_normalized_grid() {
        let board = Rect { x: 0.475, y: 0.302, width: 0.396, height: 0.391 };
        for (w, h) in [(1280, 720), (1552, 873), (1920, 1080), (2560, 1440), (3840, 2160), (1280, 960)] {
            let area = RECT { left: 0, top: 0, right: w, bottom: h };
            let shown = project(area, POINT::default(), area, board).unwrap();
            for (a, b) in shown.board.array().into_iter().zip(board.array()) {
                assert!((a-b).abs() < 1e-12);
            }
        }
    }
}
