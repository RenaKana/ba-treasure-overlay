//! Geometry, not two similar-looking probability inputs, decides identity.
use super::{reconcile, Fraction, Layout, Probe};
use super::super::{BoardGeometry, Rect};
use image::RgbaImage;

fn proposal(x: f64) -> (Layout, BoardGeometry) {
    let grid = Rect { x: 602., y: 232., w: 619., h: 341. };
    (
        Layout {
            board: [x, 45., 1251., 704.],
            cards: [-3., 31., 1276., 718.],
            peer: None,
        },
        BoardGeometry { rect: grid, printed_fit: Some(grid), measured: true, complete: true },
    )
}

fn compare(change: impl FnOnce(&mut Layout, &mut BoardGeometry), fraction: Fraction) -> Probe {
    let mut second = proposal(14.);
    change(&mut second.0, &mut second.1);
    reconcile(&RgbaImage::new(0, 0), proposal(8.), second, fraction)
}

#[test]
fn consensus_requires_the_same_measured_grid_and_tray() {
    let ok: Fraction = |_, _| Some(24);
    let Probe::Found(layout) = compare(|_, _| {}, ok) else { panic!("identical grid") };
    assert_eq!(layout.board, proposal(8.).0.board);
    assert_eq!(layout.peer, Some(proposal(14.).0.board));
    assert!(matches!(compare(|_, b| b.rect.x += 1., ok), Probe::Blocked));
    assert!(matches!(compare(|_, b| b.rect.h -= 1., ok), Probe::Blocked));
    assert!(matches!(compare(|_, b| b.printed_fit = None, ok), Probe::Blocked));
    assert!(matches!(compare(|l, _| l.cards[0] += 1., ok), Probe::Blocked));
    assert!(matches!(compare(|l, _| l.cards[2] += 1., ok), Probe::Blocked));
    let mut a = proposal(8.);
    let mut b = proposal(14.);
    a.1.measured = false;
    b.1.measured = false;
    assert!(matches!(reconcile(&RgbaImage::new(0, 0), a, b, ok), Probe::Blocked));
}

#[test]
fn consensus_needs_both_complete_matching_fractions() {
    let check = |read| matches!(compare(|_, _| {}, read), Probe::Blocked);
    assert!(check(|_, _| None));
    assert!(check(|_, c| (c[0] == 8.).then_some(45)));
    assert!(check(|_, c| (c[0] == 14.).then_some(45)));
    assert!(check(|_, c| Some(if c[0] == 8. { 45 } else { 44 })));
}
