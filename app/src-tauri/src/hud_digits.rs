//! Small, local classifier for the three *printed* HUD fields. No inventory,
//! round sequence or board labels are inputs. Unknown typefaces, clipped text,
//! weak margins and competing segmentations are left to the OCR reader.
use image::RgbaImage;
#[path = "joined_count.rs"]
mod joined;
pub(super) use joined::corroboration;

const LEVELS: [f32; 4] = [0.50, 0.58, 0.67, 0.73];
const MIN_VOTES: usize = 2;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Field {
    Remaining,
    Round,
    Count,
}

#[derive(Clone, Copy)]
struct Glyph {
    x: usize,
    y: usize,
    w: usize,
    h: usize,
    area: usize,
}

struct Ink {
    w: usize,
    h: usize,
    strength: Vec<f32>,
    light_fraction: bool,
}

impl Ink {
    fn new(image: &RgbaImage, field: Field) -> Option<Self> {
        let (w, h) = (image.width() as usize, image.height() as usize);
        // Even the smallest accepted glyph needs separate top, middle, bottom
        // strokes and gaps. Do not upscale insufficient evidence into a match.
        if h < 14 || w < 8 {
            return None;
        }
        let mut strength = Vec::with_capacity(w * h);
        let mut light_fraction = false;
        if field == Field::Round {
            // Yellow number and suffix on both the dark blue and brown headers.
            for p in image.pixels() {
                strength.push(p[0].min(p[1]).saturating_sub(p[2]) as f32);
            }
            let peak = strength.iter().copied().fold(0.0, f32::max);
            if peak < 90.0 {
                return None;
            }
            for p in &mut strength {
                *p /= peak;
            }
        } else {
            let count = field == Field::Count;
            let (xs, ys) = if count {
                (w / 6..w - w / 6, h / 5..h - h / 6)
            } else {
                (w / 3..w * 4 / 5, h / 6..h - h / 6)
            };
            let gray = |p: &image::Rgba<u8>| {
                (77 * p[0] as usize + 150 * p[1] as usize + 29 * p[2] as usize + 128) >> 8
            };
            let mut histogram = [0; 256];
            for y in ys.clone() {
                for x in xs.clone() {
                    histogram[gray(image.get_pixel(x as u32, y as u32))] += 1;
                }
            }
            let percentile = |p: usize| {
                let mut seen = 0;
                histogram
                    .iter()
                    .position(|n| {
                        seen += *n;
                        seen > xs.len() * ys.len() * p / 100
                    })
                    .unwrap_or(0) as i32
            };
            let paper = percentile(50);
            let (dark, light) = (paper - percentile(3), percentile(97) - paper);
            // Both number plates and the remaining fraction can have light ink
            // on a dark backing. Select polarity from the crop, never the event.
            let contrast = if light > dark { light } else { -dark };
            light_fraction = field == Field::Remaining && contrast > 0;
            if contrast.abs() < 35 {
                return None;
            }
            // These crops contain a slanted card rim and a sliver of the next
            // UI row. Reject ink clipped at the inner boundary below.
            let top = if count { h / 5 } else { h / 7 };
            let side = if count { w / 7 } else { 0 };
            for (x, y, p) in image.enumerate_pixels() {
                let (x, y) = (x as usize, y as usize);
                let ink = if (side..w - side).contains(&x) && (top..h - h / 9).contains(&y) {
                    ((gray(p) as i32 - paper) as f32 / contrast as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                strength.push(ink);
            }
        }
        Some(Self { w, h, strength, light_fraction })
    }

    // In a small window a yellow stroke is blended with its blue backing.
    // Clipping negative chroma to zero before estimating opacity can lose a
    // whole edge column. Measure the backing inside the actual label band,
    // not across the neighboring cyan panel or the localized white text.
    fn compensate_round(&mut self, image: &RgbaImage) -> Option<()> {
        let band = self.bounds(0, self.w, 0.50)?;
        let signal = |p: &image::Rgba<u8>| i16::from(p[0].min(p[1])) - i16::from(p[2]);
        let mut paper = Vec::new();
        let mut peak = 0;
        for y in band.y..band.y + band.h {
            for x in band.x.saturating_sub(1)..(band.x + band.w + 1).min(self.w) {
                let s = signal(image.get_pixel(x as u32, y as u32));
                if s <= 0 {
                    paper.push(s);
                }
                peak = peak.max(s);
            }
        }
        // Require at least a column's worth of background and keep neutral
        // text strictly below the lowest segmentation threshold.
        if paper.len() < band.h {
            return None;
        }
        let mid = paper.len() / 2;
        let base = *paper.select_nth_unstable(mid).1;
        if base >= 0 || peak <= -base {
            return None;
        }
        for (v, p) in self.strength.iter_mut().zip(image.pixels()) {
            *v = (f32::from(signal(p) - base) / f32::from(peak - base)).clamp(0., 1.);
        }
        Some(())
    }

    fn bounds(&self, left: usize, right: usize, threshold: f32) -> Option<Glyph> {
        let (mut x0, mut y0, mut x1, mut y1, mut area) = (self.w, self.h, 0, 0, 0);
        for y in 0..self.h {
            for x in left..right {
                if self.strength[y * self.w + x] > threshold {
                    x0 = x0.min(x);
                    y0 = y0.min(y);
                    x1 = x1.max(x);
                    y1 = y1.max(y);
                    area += 1;
                }
            }
        }
        if area == 0 {
            return None;
        }
        Some(Glyph {
            x: x0,
            y: y0,
            w: x1 - x0 + 1,
            h: y1 - y0 + 1,
            area,
        })
    }

    fn spans(&self, threshold: f32) -> Vec<Glyph> {
        let mut result = vec![];
        let mut start = None;
        for x in 0..=self.w {
            if x < self.w && (0..self.h).any(|y| self.strength[y * self.w + x] > threshold) {
                start.get_or_insert(x);
            } else if let Some(left) = start.take() {
                if let Some(glyph) = self.bounds(left, x, threshold) {
                    result.push(glyph);
                }
            }
        }
        result
    }

    fn colon(&self, g: Glyph, threshold: f32) -> bool {
        if g.w * 100 > self.h * 16
            || g.area * 1000 > self.h * self.h * 41
            || !(self.h * 16..=self.h * 48).contains(&(g.h * 100))
        {
            return false;
        }
        let mut runs = 0;
        let mut previous = false;
        for y in g.y..g.y + g.h {
            let ink = (g.x..g.x + g.w).any(|x| self.strength[y * self.w + x] > threshold);
            runs += usize::from(ink && !previous);
            previous = ink;
        }
        runs == 2
    }

    fn classify(&self, g: Glyph) -> Option<u8> {
        if g.h < 5 || g.w < 2 || g.y == 0 || g.y + g.h >= self.h {
            return None;
        }
        // Area samples retain antialiasing instead of thresholding the strokes
        // a second time. Use the glyph aspect ratio as an independent feature.
        let mut features = [0.0; 96];
        for v in 0..48 {
            let row = (g.y + (2 * v + 1) * g.h / 96) * self.w;
            for u in 0..32 {
                features[v / 4 * 8 + u / 4] +=
                    self.strength[row + g.x + (2 * u + 1) * g.w / 64] / 16.0;
            }
        }
        let mut best = f32::INFINITY;
        let mut second = best;
        let mut label = 0;
        for &(symbol, aspect, descriptor) in PROTOTYPES {
            let shape = 0.6 * (g.w as f32 / g.h as f32 - aspect as f32 / 100.0).powi(2);
            if shape > second.min(0.08) {
                continue;
            }
            let error = shape
                + features
                    .iter()
                    .zip(descriptor)
                    .map(|(&a, &b)| {
                        let value = if b <= b'9' { b - b'0' } else { b - b'a' + 10 };
                        (a - value as f32 / 15.0).powi(2)
                    })
                    .sum::<f32>()
                    / 96.0;
            if error < best {
                if label != symbol {
                    second = best;
                    label = symbol;
                }
                best = error;
            } else if label != symbol {
                second = second.min(error);
            }
        }
        (best < 0.067 && second - best > 0.013).then_some(label)
    }

    fn digit(&self, g: Glyph) -> Option<u32> {
        // The multiplication mark is shorter than any decimal glyph.
        if g.h < 7 {
            return None;
        }
        let symbol = self.classify(g)?;
        symbol.is_ascii_digit().then(|| u32::from(symbol - b'0'))
    }

    // At small sizes even the slash can touch its neighbors. Partition the
    // full run by its measured tabular advance, allowing one pixel of raster
    // rounding per cut. Never select a convenient numerator if alternatives
    // survive, and never crop an extra glyph off either end of the fraction.
    fn joined_fraction(&self, spans: &[Glyph], threshold: f32) -> Option<u32> {
        let left = spans.first()?.x;
        let last = spans.last()?;
        let right = last.x + last.w;
        if right == self.w || right - left < 15 {
            return None;
        }
        let cuts = |i: usize| {
            let center = left + ((right - left) * i + 2) / 5;
            center - 1..=center + 1
        };
        let digit = |start, end| self.digit(self.bounds(start, end, threshold)?);
        let mut result = None;
        for slash in cuts(2) {
            let suffix = cuts(3).any(|four| {
                self.bounds(slash, four, threshold)
                    .and_then(|g| self.classify(g))
                    == Some(b'/')
                    && cuts(4)
                        .any(|five| digit(four, five) == Some(4) && digit(five, right) == Some(5))
            });
            if !suffix {
                continue;
            }
            for split in cuts(1) {
                let (Some(a), Some(b)) = (digit(left, split), digit(split, slash)) else {
                    continue;
                };
                let value = 10 * a + b;
                if result.is_some_and(|other| other != value) {
                    return None;
                }
                result = Some(value);
            }
        }
        result.filter(|&n| n <= 45)
    }

    fn count_pair(&self, glyphs: &[Glyph]) -> Option<u32> {
        // Do not silently take the last digit of x11, or just a
        // vertical line on a blank plate. Other formats go to OCR.
        let [prefix, value] = glyphs else {
            return None;
        };
        if prefix.x <= self.w / 7
            || value.x + value.w >= self.w - self.w / 7
            || value.h * 3 < self.h
            || prefix.h >= value.h
            || self.classify(*prefix)? != b'x'
        {
            return None;
        }
        self.digit(*value)
    }

    fn read_at(&self, field: Field, threshold: f32) -> Option<u32> {
        let glyphs = self.spans(threshold);
        let digit = |g| self.digit(g);
        match field {
            Field::Count => self.count_pair(&glyphs),
            Field::Round => {
                // A contiguous run of digits in “第…轮” or “…回目”, plus
                // exactly two full-height label glyphs. Treat a merged or
                // broken digit as unreadable, never as a shorter suffix.
                let n = glyphs.len().checked_sub(2)?;
                // Match the outer OCR reader’s 1..10000 domain.
                if n == 0 || n > 4 {
                    return None;
                }
                let narrow = |g: &Glyph| g.w * 100 < g.h * 78 && g.h * 10 > self.h * 3;
                let first = usize::from(!narrow(&glyphs[0]));
                let mut round = 0;
                for (i, &g) in glyphs.iter().enumerate() {
                    if (first..first + n).contains(&i) {
                        if !narrow(&g) {
                            return None;
                        }
                        round = 10 * round + digit(g)?;
                        if round == 0 {
                            return None;
                        }
                    } else if !(g.h * 78..=g.h * 125).contains(&(g.w * 100))
                        || !(self.h * 37..=self.h * 65).contains(&(g.h * 100))
                    {
                        return None;
                    }
                }
                Some(round)
            }
            Field::Remaining => {
                let colon = glyphs.iter().rposition(|&g| self.colon(g, threshold))?;
                let field = &glyphs[colon + 1..];
                if field.len() < 5 && field.iter().any(|g| g.w >= g.h) {
                    return self.joined_fraction(field, threshold);
                }
                if !(4..=5).contains(&field.len()) {
                    return None;
                }
                let (left, right) = field.split_at(field.len() - 3);
                // A literal slash and both denominator glyphs are required.
                if self.classify(right[0])? != b'/'
                    || digit(right[1])? != 4
                    || digit(right[2])? != 5
                    || right[2].x + right[2].w >= self.w
                {
                    return None;
                }
                let value = match left {
                    [a, b] => 10 * digit(*a)? + digit(*b)?,
                    [g] => digit(*g)?,
                    _ => return None,
                };
                (value <= 45).then_some(value)
            }
        }
    }
}

// Backing evidence for OCR, never a reading by itself. At small sizes the
// digit edges of a complete numerator and a complete /45 can be sharp at
// different thresholds. Require the same segmentation, literal slash, and
// no competing glyph at any level. Keep the ordinary whole-field reader strict.
pub(super) fn fraction_support(image: &RgbaImage) -> Option<u32> {
    let ink = Ink::new(image, Field::Remaining)?;
    let mut columns = None;
    let mut labels = [None; 5];
    let mut numerator = None;
    let mut denominator = false;
    for threshold in LEVELS {
        let glyphs = ink.spans(threshold);
        let colon = glyphs.iter().rposition(|&g| ink.colon(g, threshold))?;
        let field = &glyphs[colon + 1..];
        if !(4..=5).contains(&field.len()) || *columns.get_or_insert(field.len()) != field.len() {
            return None;
        }
        let slash = field.len() - 3;
        let last = field.last()?;
        if last.x + last.w >= ink.w || ink.classify(field[slash])? != b'/' {
            return None;
        }
        let mut current = [None; 5];
        for (i, &g) in field.iter().enumerate() {
            if i == slash {
                continue;
            }
            if let Some(n) = ink.digit(g) {
                if *labels[i].get_or_insert(n) != n {
                    return None;
                }
                current[i] = Some(n);
            }
        }
        if let Some(value) = match current[..slash] {
            [Some(tens), Some(ones)] if tens != 0 => Some(10 * tens + ones),
            [Some(n)] => Some(n),
            _ => None,
        } {
            numerator = Some(value);
        }
        denominator |= current[slash + 1] == Some(4) && current[slash + 2] == Some(5);
    }
    numerator.filter(|&n| denominator && n <= 45)
}

pub(super) fn read(image: &RgbaImage, field: Field) -> Option<u32> {
    let mut ink = Ink::new(image, field)?;
    let mut accepted = None;
    // A second view must pass on its own. Do not pool weak votes or
    // resolve a disagreement by choosing the more convenient reading.
    for corrected in [false, true] {
        let levels: &[f32] = if !corrected {
            &LEVELS
        } else if field == Field::Round {
            ink.compensate_round(image)?;
            &LEVELS
        } else if ink.light_fraction {
            // Thin cream strokes on wood can split a digit and merge the
            // slash at adjacent raster phases. Both softer segmentations
            // must read the complete fraction, including the colon and /45.
            &[0.30, 0.40]
        } else {
            break;
        };
        let mut votes = 0;
        for &threshold in levels {
            if let Some(value) = ink.read_at(field, threshold) {
                if accepted.is_some_and(|other| other != value) {
                    return None;
                }
                accepted = Some(value);
                votes += 1;
            }
        }
        // At a fractional render scale the × can touch the digit, or
        // two numerator strokes can merge. Refine only a single complete
        // reading; still require a second full parse and reject conflicts.
        if !corrected && votes == 1 && field != Field::Round {
            for threshold in [0.40, 0.63, 0.71, 0.79] {
                if let Some(value) = ink.read_at(field, threshold) {
                    if Some(value) != accepted {
                        return None;
                    }
                    votes += 1;
                }
            }
        }
        if votes >= MIN_VOTES {
            return accepted;
        }
    }
    None
}

// Glyph, width/height in percent, and 8×12 four-bit ink densities. Derived
// from labelled HUD fields only; no board positions or quantities per round.
// The calibration sources and independent replay set are documented in the
// fixture notes. Alternatives here are fonts/raster phases, not word images.
#[rustfmt::skip]
const PROTOTYPES: &[(u8, u8, &[u8; 96])] = &[
    // Low-resolution raster phases of the same calibration typefaces.
    (b'1', 36, b"44bbff77ffffff99bb88ff992233ff990022ff990022ff990022ff990022ff990022ff990022ff990022ff990022ff99"),
    (b'x', 100, b"7d7202bf6c9414bd2ae959e916cbabb503beee81017cfc40017cfc4002beee8016cbabb52ae959d99d9414cdbe8303bf"),
    (b'5', 64, b"9cddddc8dd988885db422221db433200decccb61acbbbcb6454347dc000003be310002aec61015cdfb4149ea9eeeeea2"),
    (b'x', 100, b"fa604cd8fa604cd87dd8dc917dd8dc9107afd51007afd51008cfe63008cfe6309dc5bdb29dc5bdb2f8402acaf8402aca"),
    (b'0', 60, b"047bb6306bcbbca4bca56cc9f95007bef730059ff620037ff510036ff620037ff730059fea7129cdbcb56cc94ceefda2"),
    (b'x', 71, b"b610137cc841259cfdb44cdeabd99db95affee9417ceeb6127cedb627bfccfa6bbc78cbafc823acfb621137b9500015a"),
    (b'2', 60, b"5beffeb5cca67cdbe9622acd83102acc10016cd80014fda2048fc4103acc31009cc60000edb65554ddcaaba989aaaa98"),
    (b'2', 64, b"39effd71de968bd8fa3236eba51016ea21015bc50014ad82017bc82015cd83005cc71000cd621111fc533332ffffffeb"),
    (b'/', 45, b"0000018c000005dd00001bf700016ec00003be500018fa20003dc300029e810006fc40000ce500007fb20000fe700000"),
    (b'/', 31, b"0000028f000029ac00004e9400037f700008a950011bb210036ba00007d8400018f51000baa30000e9410000f8000000"),
    (b'0', 67, b"017cc71007ecce705e9118e69f4004facd2002dccd1001cdcc1001cdcd2001dcaf4004ea6e8118e718ecce81018cc820"),
    (b'0', 62, b"07fffe205fa01cf2de1004f7fc0000fbf90000fdf90000fef90000fdfb0000fcee1003f86f600af21cdbbe9000598300"),
    (b'0', 62, b"007ed5002dfccfc19fc33ef6ff3008fdff0001ffff0000ffff0000ffff0000ffff0003ffef600bfb7fd57ff409ffff60"),
    (b'0', 65, b"017cc93018d87cb24c8005d89c20009ccc10006edb00005fea00005fdb00006fbc10007d6d5002ca2bb439d505dfee80"),
    (b'1', 35, b"01469cb66addefebbb969feb00008feb00008feb00008feb00008feb00008feb00008feb00008feb00008feb00007eeb"),
    (b'1', 62, b"002ef1007ffff1006bbff100001ff100001ff100001ff100001ff100001ff100001ff100001ff100bbbffbb7fffffff9"),
    (b'1', 43, b"00008cc71124dfea7abdffeabdeeffea2334efea0002dfea0002dfea0002dfea0002dfea0002dfea0002dfea0001ded9"),
    (b'1', 33, b"012479cc36bceeff7aba8aef122126df000026df000026df000026df000026df000026df000026df000026df000014ac"),
    (b'1', 33, b"000139bd11269eff78acefffbcdddfff00036eef00036eef00036eef00036eef00036eef00036eef00036eef00014bbc"),
    (b'1', 67, b"18fff6003ffff600011ff600000ff600000ff600000ff600000ff600000ff600000ff600000ff6008bbffdbbbfffffff"),
    (b'2', 60, b"038cca614cecbde8bf7214decb0000bf320005ec00005ee5002afc4002afa3001afa10009f910000dfa66666dffffffe"),
    (b'2', 69, b"03dff6104ecbdfa019305ef000000bf000002cf000005ec00003af600018ea20017eb20007ec50007dfecbb9cffffffc"),
    (b'2', 62, b"007dd6005fdccfe27c524df9010008ff000008fd00001df700006fe20004df70005df60005df71005dfeaabbffffffff"),
    (b'3', 62, b"049cc8305cdbceb3dc3117e9c60004da00123ae6029cdfa101478cd6000003dcb40001cefa3005dc8ddabec5159cc940"),
    (b'3', 62, b"6efffe30a9004ef100000df200001ee10078ac6000cdfb2000468da1000008f5100003f9b2000bf6ecbbbfc1048a8300"),
    (b'3', 62, b"03bdb300ceccdfb189326ff400000ff500126fd20089ec6000defc6000567fe500000afd70000cffdb65aff8afffff80"),
    (b'3', 67, b"5dffffd34e734cfc020006fe000007fd00137ef4006ffe500048afd5000005fe000002df440004efcea78efd5cffffb3"),
    (b'3', 62, b"007dd7004fdccff52b523cfd010007ff00113cf90059bf82007def8200367afa000001ff220001ffcc956cfe4fffffe2"),
    (b'3', 69, b"03dff9203ecbcfd008304df100001cf200148eb0004cec50003adc8000036df400000afa16000bf9adb9aef20bfffd30"),
    (b'3', 64, b"16bdda404efdefc1beb46df7bd602cf833115de5003adfb10039bee522012bfbca2008eded711aecafebbef72beefea1"),
    (b'3', 65, b"049cda505cb78cc4bb2003c8740001ba000115c70029ada200289cc4000013bb2000008fe700009eac6347d93afeefa3"),
    (b'4', 65, b"00004c810002afb10006deb2004d89b202ab29b206d519b25c801ab2ab311ab2ec999dd967777cd701111ab2000009b2"),
    (b'4', 75, b"0005cfe00019efe0004dbde0028c7ce005e83ce00bd32ce05e912ce0bfeddffd9ccccefc11113ce100002ce000002ce0"),
    (b'4', 66, b"0002be500008ff80002d7f8001b82f8005e12f801c502f808b002f80e9556fa4beeeeffc01113f8100002f8000001d60"),
    (b'4', 64, b"0004ad700019efc0004defc0029ccfc008e78fc01cc37fc0ad607fc0ec659fd4effffffd6888bfe700007fc000006eb0"),
    (b'5', 65, b"1cfffff74e8555516e3000007d2110009dadeb60bfb78de5451003dc000001ae940001aeeb2004ec7ec78dd406bdda40"),
    (b'5', 67, b"5ffffff36fe777727fb000008f9000009fdffb30affffff202000ffc000009ff000008ff90000ffcff77eff3afffff50"),
    (b'5', 62, b"3ffffff34f8444415f5000005f5221006fa9ba6039657cd3020007f8000003fa100003f993112af5bca9be9104797300"),
    (b'6', 65, b"016bdb7218e979d93da001799d300000bc367520deceeea3ee7103cbec20007edc10005f9c30008e4da447da18efefb3"),
    (b'6', 62, b"007bca602cecacd5afa20360ee300000fb256520fc9bcda2fd966cf7fc2007fcfc0005fdde4008fa7fc78de505dffc40"),
    (b'7', 67, b"fffffffe555557f800000de000006f100000fc000004f300000ef100000fb000002f9000006f7000009f500000af4000"),
    (b'7', 68, b"ceeeeefd334444ad000003ca000006d500000ab100002f8000007e400001c9100004e5000009f100001e8000004e4000"),
    (b'8', 62, b"08ffff705f7009f3af1001f67f5003f41af85b9007ecdf506c758eb3db0017f9f70000fefc1002fc6ebabce401799600"),
    (b'9', 65, b"038cda503bc87bc68d5002bbdb00006edb00006fac20009f3cd88bef04acc99f0002207e991002cb7d8339d719eeee91"),
    (b'x', 93, b"892003a8ae7009e95dd34ec419faaf8103cffb20017ff60002aff91006edee503be66eb38eb11ce8ec4005db96100178"),
    (b'x', 89, b"ff600ff5bfc06fe27fe2afb01ff7ef4005fffc0002fff40004fff4000cfffc004fe2ff50bfa0bfc1ef608ff3ff000ffa"),
    (b'x', 89, b"bfd008fe4fe40df61df72fe207fe7fa000efff1000bffd0000bffd0002ffff200df5afc04ee13fe47fc01df7ef6007ff"),
    (b'x', 78, b"ff7204ffbec539ec7de76be90bfaafc203cffe7001cffc2003cffc2009effe704ce88fc3be946cebef724afeff4004ff"),
];
