//! Real mid-round captures. Only the OCR service responses are injected
//! in the disagreement test; detection, crops and cache are production code.
use super::*;
use crate::vision::{Layout, Recognizer};

fn example(scale: &str) -> (RgbaImage, Layout) {
    let folder = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hybrid-ocr");
    let image = image::open(folder.join(format!("progress-4k-{scale}-0.png")))
        .unwrap().into_rgba8();
    let layout = Recognizer::new().locate_with_readers(
        &image, printed_remaining, paired_fraction,
    ).unwrap();
    assert!(layout.peer.is_some());
    (image, layout)
}

#[test]
fn fraction_requires_complete_consistent_views_and_propagates_timeout() {
    let (image, layout) = example("1x");
    let peer = layout.peer.unwrap();
    for canvas in [layout.board, peer] {
        assert_eq!(printed_remaining(&image, canvas), None);
        assert_eq!(paired_fraction(&image, canvas), Some(39));
    }
    let check = |replies: [&str; 4]| {
        let mut responses = replies.into_iter();
        verified_fraction(&image, layout.board, peer, |_, _| {
            Ok(responses.next().unwrap().into())
        }).unwrap()
    };
    let ok = "剩 餘 欄 位 數 量 ： 3 9 ／ 4 5";
    assert_eq!(check([ok; 4]), Some(39));
    for i in 0..4 {
        for bad in ["", "39", "/45", "9/45", "39/4", "39/46", "39/045", "39/45/45",
                    "39/45 8", "4:39/45", "039/45", "38/45", "46/45", "3?/45"] {
            let mut answers = [ok; 4];
            answers[i] = bad;
            assert_eq!(check(answers), None, "view {i}: {bad}");
        }
    }
    assert_eq!(check(["38/45"; 4]), None);
    assert_eq!(verified_fraction(&image, layout.board, peer, |_, _| Err(ReadError::Timeout)),
               Err(ReadError::Timeout));
}

#[test]
fn fraction_rechecks_only_changed_inputs_and_does_not_mix_readers() {
    // The Rust test runner is not a Tauri or WGC thread. Give this thread
    // its own COM initialization for the real WinRT calls below.
    use windows::Win32::System::Com::{CoInitializeEx, CoUninitialize, COINIT_MULTITHREADED};
    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { CoUninitialize() }
        }
    }
    unsafe { CoInitializeEx(None, COINIT_MULTITHREADED).ok().expect("Windows OCR apartment") };
    let _apartment = Apartment;

    let (frame, layout) = example("1x");
    let mut reader = Reader::default();
    let first = reader.read_layout(&frame, layout, None);
    assert_eq!((first.remaining, first.round.as_deref()), (Some(39), Some("9")));
    assert!(first.remaining_ocr && first.ocr_calls >= 4);
    let same = reader.read_layout(&frame, layout, None);
    assert!(same.remaining_ocr && same.ocr_calls == 0 && same.remaining == Some(39));

    // Change one pixel in the outer fraction strip visible only to the peer.
    let peer = layout.peer.unwrap();
    let [x, y, w, _] = REMAINING_VIEWS[0];
    let right = (peer[0] + peer[2] * (x + w)).ceil() as u32;
    let top = (peer[1] + peer[3] * y).ceil() as u32;
    let mut shifted = frame.clone();
    shifted.get_pixel_mut(right - 1, top + 4)[0] ^= 1;
    let a = field_inputs(&frame, layout).unwrap();
    let b = field_inputs(&shifted, layout).unwrap();
    assert_eq!(a.crops, b.crops);
    assert_eq!(a.peer_round, b.peer_round);
    assert_ne!(a.peer_remaining, b.peer_remaining);
    let second = reader.read_layout(&shifted, layout, None);
    assert!(second.remaining_ocr && second.ocr_calls == 4 && second.remaining == Some(39));

    let mut hidden = frame.clone();
    for y in 203..221 {
        for x in 966..991 {
            hidden.put_pixel(x, y, Rgba([77, 77, 77, 255]));
        }
    }
    let missing = reader.read_layout(&hidden, layout, None);
    assert!(missing.remaining.is_none() && missing.fraction_pending && missing.error.is_some());
    assert!(!missing.remaining_ocr);
    let restored = reader.read_layout(&frame, layout, None);
    assert!(restored.remaining_ocr && restored.remaining == Some(39) && restored.error.is_none());
    let (sharp, direct) = example("2x");
    let fast = reader.read_layout(&sharp, direct, None);
    assert_eq!(fast.remaining, Some(39));
    assert!(!fast.remaining_ocr);
}
