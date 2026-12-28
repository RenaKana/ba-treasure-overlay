//! Desktop snapshot solver. Public coordinates are row-major; the sweep is not.
mod count;

use count::{Board, Move, CELLS, HEIGHT, TYPES, WIDTH};
use serde::{Deserialize, Serialize};
use wasm_bindgen::prelude::*;

// Ask for a map, not a struct: the JS struct accessor skips unknown fields.
// Remote derive supplies the field decoder without also accepting tuples.
macro_rules! require_object {
    ($ty:ident) => {
        impl<'de> Deserialize<'de> for $ty {
            fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
                struct Object;
                impl<'de> serde::de::Visitor<'de> for Object {
                    type Value = $ty;
                    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                        f.write_str(stringify!($ty))
                    }
                    fn visit_map<M: serde::de::MapAccess<'de>>(
                        self,
                        map: M,
                    ) -> Result<$ty, M::Error> {
                        $ty::deserialize(serde::de::value::MapAccessDeserializer::new(map))
                    }
                }
                d.deserialize_map(Object)
            }
        }
    };
}

require_object!(Input);
require_object!(Item);
require_object!(Rule);
require_object!(Rect);

#[derive(Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
struct Input {
    // serde-wasm-bindgen's tuple reader can ignore trailing JS array elements.
    items: Vec<Item>,
    cells: Vec<String>,
    #[serde(default)]
    candidate_constraints: Vec<Rule>,
    #[serde(default)]
    excluded_placements: Vec<Inferred>,
}

#[derive(Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
struct Item {
    width: u32,
    height: u32,
    remaining_count: u32,
}

#[derive(Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
struct Rule {
    anchor: usize,
    item_index: usize,
    placements: Vec<Rect>,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(remote = "Self", deny_unknown_fields)]
struct Rect {
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Inferred {
    item_index: usize,
    x: usize,
    y: usize,
    width: usize,
    height: usize,
}

#[derive(Serialize)]
struct Output {
    probs: Vec<Vec<f64>>,
    error: &'static str,
    precision: Option<&'static str>,
    total_patterns: String,
    samples: u64,
    inferred_placements: Vec<Inferred>,
}

impl Output {
    fn failure(error: &'static str) -> Self {
        Self {
            probs: vec![],
            error,
            precision: None,
            total_patterns: "0".into(),
            samples: 0,
            inferred_placements: vec![],
        }
    }
}

const INVALID: &str = "input_error: invalid input shape or value type";
const IMPOSSIBLE: &str =
    "no_valid_configuration: observations, remaining counts, and candidates are inconsistent";

fn bit(i: usize) -> u64 {
    1 << (i % WIDTH * HEIGHT + i / WIDTH)
}

impl Rect {
    fn mask(self) -> u64 {
        let mut bits = 0;
        for x in self.x..self.x + self.width {
            bits |= ((1 << self.height) - 1) << (x * HEIGHT + self.y);
        }
        bits
    }
}

impl Item {
    fn orientations(&self) -> impl Iterator<Item = (usize, usize)> {
        let (w, h) = (self.width as usize, self.height as usize);
        std::iter::once((w, h))
            .chain((w != h).then_some((h, w)))
            .filter(|&(x, y)| (1..=WIDTH).contains(&x) && (1..=HEIGHT).contains(&y))
    }
}

impl Input {
    fn prepare(&self) -> Result<(Board, Vec<Inferred>), &'static str> {
        let items: &[Item; TYPES] = self.items.as_slice().try_into().map_err(|_| INVALID)?;
        if self.cells.len() != CELLS
            || items
                .iter()
                .any(|item| item.remaining_count > 7 || item.orientations().next().is_none())
        {
            return Err(INVALID);
        }
        let counts = items.each_ref().map(|item| item.remaining_count as usize);
        let areas = items
            .each_ref()
            .map(|item| (item.width * item.height) as usize);
        if (0..TYPES).map(|k| counts[k] * areas[k]).sum::<usize>() > CELLS {
            return Err("input_error: total remaining item area exceeds 45 cells");
        }

        let mut free = 0;
        let mut hits = [0; TYPES];
        for (i, cell) in self.cells.iter().enumerate() {
            match cell.as_str() {
                "empty" | "completed" => continue,
                "unknown" => {}
                "item0" => hits[0] |= bit(i),
                "item1" => hits[1] |= bit(i),
                "item2" => hits[2] |= bit(i),
                _ => return Err(INVALID),
            }
            free |= bit(i);
        }

        let mut anchors = 0;
        let mut inferred = Vec::new();
        for rule in &self.candidate_constraints {
            let k = rule.item_index;
            if rule.anchor >= CELLS
                || k >= TYPES
                || hits[k] & bit(rule.anchor) == 0
                || rule.placements.is_empty()
            {
                return Err(INVALID);
            }
            if anchors & bit(rule.anchor) != 0 {
                return Err("input_error: duplicate constraint anchor");
            }
            anchors |= bit(rule.anchor);
            for r in &rule.placements {
                if !items[k].orientations().any(|wh| wh == (r.width, r.height))
                    || r.x > WIDTH - r.width
                    || r.y > HEIGHT - r.height
                    || r.mask() & bit(rule.anchor) == 0
                {
                    return Err(INVALID);
                }
            }
            let r = rule.placements[0];
            if rule.placements.iter().all(|&other| other == r) {
                inferred.push(Inferred {
                    item_index: k,
                    x: r.x,
                    y: r.y,
                    width: r.width,
                    height: r.height,
                });
            }
        }
        inferred.sort_unstable();
        inferred.dedup();

        for p in &self.excluded_placements {
            if p.item_index >= TYPES ||
                !items[p.item_index].orientations().any(|wh| wh == (p.width,p.height)) ||
                p.x > WIDTH - p.width || p.y > HEIGHT - p.height {
                return Err(INVALID);
            }
        }
        let required = hits.into_iter().fold(0, |a, b| a | b);
        let mut moves = Vec::new();
        for (k, item) in items.iter().enumerate() {
            if counts[k] == 0 {
                continue;
            }
            let forbidden = !free | (required ^ hits[k]);
            for (width, height) in item.orientations() {
                for x in 0..=WIDTH - width {
                    for y in 0..=HEIGHT - height {
                        let rect = Rect {
                            x,
                            y,
                            width,
                            height,
                        };
                        let mask = rect.mask();
                        if mask & forbidden == 0
                            && !self.excluded_placements.contains(&Inferred {
                                item_index: k, x, y, width, height,
                            })
                            && self.candidate_constraints.iter().all(|rule| {
                                mask & bit(rule.anchor) == 0 || rule.placements.contains(&rect)
                            })
                        {
                            moves.push(Move { mask, group: k });
                        }
                    }
                }
            }
        }
        Ok((
            Board {
                free,
                required,
                moves,
                counts,
                areas,
            },
            inferred,
        ))
    }

    fn solve(&self) -> Result<Output, &'static str> {
        let (board, inferred_placements) = self.prepare()?;
        let (total, marginal) = board.solve().ok_or(IMPOSSIBLE)?;
        let probs = (0..1 << TYPES)
            .map(|selection| {
                (0..CELLS)
                    .map(|cell| {
                        let i = bit(cell).trailing_zeros() as usize;
                        let numerator: u128 = (0..TYPES)
                            .filter(|k| selection & (1 << k) != 0)
                            .map(|k| marginal[k][i])
                            .sum();
                        numerator as f64 / total as f64
                    })
                    .collect()
            })
            .collect();
        Ok(Output {
            probs,
            error: "",
            precision: Some("exact"),
            total_patterns: total.to_string(),
            // Match the desktop exact convention when representable in JS.
            // No random samples exist; never round a large integer into this field.
            samples: if total < (1 << 53) { total as u64 } else { 0 },
            inferred_placements,
        })
    }
}

#[wasm_bindgen]
pub fn solve_snapshot(value: JsValue) -> JsValue {
    let answer = serde_wasm_bindgen::from_value::<Input>(value)
        .map_err(|_| INVALID)
        .and_then(|input| input.solve())
        .unwrap_or_else(Output::failure);
    answer
        .serialize(&serde_wasm_bindgen::Serializer::new().serialize_missing_as_null(true))
        .unwrap()
}
