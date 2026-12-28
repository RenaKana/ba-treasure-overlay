use super::*;
use crate::vision::{Layout, Recognizer};

fn sample() -> RgbaImage {
    let source = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests/fixtures/hybrid-ocr/return-4k-2x-0.png");
    image::open(source).unwrap().into_rgba8()
}

#[test]
fn consensus_header_checks_distinguish_missing_and_disagreeing_rounds() {
    // These actual crops use Windows OCR. Inject replies at precisely that
    // boundary; the two proposed cameras must both be consulted.
    let image = sample();
    let layout = Recognizer::new().locate_layout(&image, printed_remaining).unwrap();
    assert!(layout.peer.is_some());
    let read = |a, b| read_round(&image, layout, |r| Ok(if r == layout.board { a } else { b })).unwrap();
    assert_eq!(read(Some(9), Some(9)).as_deref(), Some("9"));
    assert_eq!(read(Some(9), Some(8)), None);
    assert_eq!(read(None, Some(9)), None);
    assert_eq!(read(Some(9), None), None);
    assert_eq!(read(None, None), None);
}

#[test]
fn consensus_round_cache_covers_the_second_view_and_recovery() {
    let mut reader = Reader::default();
    let frame = sample();
    let layout = Recognizer::new().locate_layout(&frame, printed_remaining).unwrap();
    let first = reader.read_layout(&frame, layout, None);
    assert_eq!(first.round.as_deref(), Some("9"));
    assert_eq!((first.remaining, first.counts), (Some(45), [Some(4),Some(3),Some(1)]));
    assert_eq!(reader.read_layout(&frame, layout, None).ocr_calls, 0);
    let mut changed = frame.clone();
    let x = (layout.peer.unwrap()[0] + layout.board[2] * (ROUND_VIEWS[0][0]+ROUND_VIEWS[0][2])).ceil() as u32 - 1;
    let y = (layout.board[1]+layout.board[3]*ROUND_VIEWS[0][1]).ceil() as u32;
    changed.get_pixel_mut(x, y)[0] ^= 1;
    let a = field_inputs(&frame, layout).unwrap();
    let b = field_inputs(&changed, layout).unwrap();
    assert_eq!(a.crops, b.crops);
    assert_ne!(a.peer_round, b.peer_round);
    let reread = reader.read_layout(&changed, layout, None);
    assert!(reread.ocr_calls > 0);
    assert_eq!(reread.round.as_deref(), Some("9"));

    let missing = Layout { peer: Some([0., 0., 640., 360.]), ..layout };
    let mut obscured = frame.clone();
    // Cover only the other header; the original remains readable.
    for y in 60..87 {
        for x in 405..524 {
            obscured.put_pixel(x, y, Rgba([75,75,75,255]));
        }
    }
    let refused = reader.read_layout(&obscured, missing, None);
    assert!(refused.round_pending && refused.error.is_some() && refused.round.is_none());
    let restored = reader.read_layout(&frame, layout, None);
    assert_eq!(restored.round.as_deref(), Some("9"));
    assert!(restored.error.is_none());
}
