//! The original placement format uses one-based group indices and coordinates.
//! Keep its conversion local to the regression fixtures.
use anyhow::{anyhow, ensure};
use wasm_solver::{
    grid::{Coord, Map2d},
    problem::{self, GameState, Item, ItemGroup},
};

#[derive(Clone)]
pub struct LegacyInput {
    pub item_and_placement: Vec<LegacyItemAndPlacement>,
    pub open_map: Vec<bool>,
}

#[derive(Clone)]
pub struct LegacyItemAndPlacement {
    pub item: LegacyItemSet,
    pub placements: Vec<LegacyPlacedItem>,
}

impl TryFrom<LegacyInput> for GameState {
    type Error = anyhow::Error;

    fn try_from(value: LegacyInput) -> Result<Self, Self::Error> {
        ensure!(
            value.item_and_placement.len() == GameState::ITEM_GROUP_COUNT,
            "input_error: exactly 3 item groups required"
        );
        ensure!(
            value.open_map.len() == GameState::WIDTH * GameState::HEIGHT,
            "input_error: exactly 45 cells required"
        );
        let mut total_area = 0;
        for group in &value.item_and_placement {
            let item = &group.item.item;
            ensure!(
                item.width > 0
                    && item.height > 0
                    && GameState::item_fits(item.width as usize, item.height as usize),
                "input_error: item rectangle must fit the 9 by 5 board in either orientation"
            );
            ensure!(
                (0..=7).contains(&group.item.count),
                "input_error: item count must be from 0 to 7"
            );
            total_area += item.width * item.height * group.item.count;
        }
        ensure!(
            total_area <= (GameState::WIDTH * GameState::HEIGHT) as i32,
            "input_error: total item area exceeds 45 cells"
        );
        let open_map = Map2d::new(value.open_map, GameState::WIDTH, GameState::HEIGHT);
        let mut remaining_items = [
            value.item_and_placement[0].item.clone(),
            value.item_and_placement[1].item.clone(),
            value.item_and_placement[2].item.clone(),
        ]
        .map(|item_set| {
            ItemGroup::new(
                Item::new(
                    item_set.item.height as usize,
                    item_set.item.width as usize,
                    item_set.item.index as usize,
                ),
                item_set.count as usize,
            )
        });

        let mut placed_items = vec![];

        for placed_item in value
            .item_and_placement
            .iter()
            .flat_map(|ip| ip.placements.iter())
        {
            ensure!(
                (1..=3).contains(&placed_item.item.index),
                "input_error: invalid placed item index"
            );
            let group_index = placed_item.item.index as usize - 1;
            let shape = remaining_items[group_index].item;
            ensure!(
                placed_item.item.width > 0
                    && placed_item.item.height > 0
                    && ((placed_item.item.width as usize == shape.width()
                        && placed_item.item.height as usize == shape.height())
                        || (placed_item.item.width as usize == shape.height()
                            && placed_item.item.height as usize == shape.width())),
                "input_error: placed item dimensions must match its group"
            );
            ensure!(
                remaining_items[group_index].count > 0,
                "input_error: too many placed items"
            );
            ensure!(
                placed_item.row >= 1 && placed_item.col >= 1,
                "input_error: placed item is outside the board"
            );
            let mut item = Item::new(
                placed_item.item.height as usize,
                placed_item.item.width as usize,
                placed_item.item.index as usize - 1,
            );

            if placed_item.rotated {
                item = item.rotate().unwrap_or(item);
            }

            ensure!(
                (placed_item.row as usize - 1)
                    .checked_add(item.height())
                    .is_some_and(|end| end <= GameState::HEIGHT)
                    && (placed_item.col as usize - 1)
                        .checked_add(item.width())
                        .is_some_and(|end| end <= GameState::WIDTH),
                "input_error: placed item is outside the board"
            );
            remaining_items[item.item_index()].count -= 1;

            let item = problem::PlacedItem {
                item,
                coord: Coord::new(placed_item.row as usize - 1, placed_item.col as usize - 1),
            };

            placed_items.push(item);
        }

        // 閲嶃仾銇ｃ仸銇勩仾銇勩亱銉併偋銉冦偗
        let mut overlap_map = Map2d::new_with(0u32, GameState::WIDTH, GameState::HEIGHT);
        let mut counts = [0; GameState::ITEM_GROUP_COUNT];
        let mut labels = vec![];

        for (i, placed) in placed_items.iter().enumerate() {
            counts[placed.item.item_index()] += 1;
            labels.push((
                placed.item.item_index() + 1,
                counts[placed.item.item_index()],
            ));

            let row0 = placed.coord.row;
            let col0 = placed.coord.col;
            let row1 = row0 + placed.item.height();
            let col1 = col0 + placed.item.width();

            for row in row0..row1 {
                for col in col0..col1 {
                    overlap_map[Coord::new(row, col)] |= 1 << i;
                }
            }
        }

        for row in 0..GameState::HEIGHT {
            for col in 0..GameState::WIDTH {
                let mut flag = overlap_map[Coord::new(row, col)];
                if flag.count_ones() > 1 {
                    let i = flag.trailing_zeros() as usize;
                    let (item0, index0) = labels[i];
                    flag ^= 1 << i;
                    let j = flag.trailing_zeros() as usize;
                    let (item1, index1) = labels[j];

                    return Err(anyhow!(
                        "overlap {} {} {} {} {} {}",
                        item0,
                        index0,
                        item1,
                        index1,
                        row + 1,
                        col + 1
                    ));
                }
            }
        }

        Ok(GameState::new(open_map, remaining_items, placed_items))
    }
}

#[derive(Clone)]
pub struct LegacyItemSet {
    pub item: LegacyItem,
    pub count: i32,
}

#[derive(Clone)]
pub struct LegacyItem {
    pub width: i32,
    pub height: i32,
    pub index: i32,
}

#[derive(Clone)]
pub struct LegacyPlacedItem {
    pub item: LegacyItem,
    pub rotated: bool,
    pub row: i32,
    pub col: i32,
}
