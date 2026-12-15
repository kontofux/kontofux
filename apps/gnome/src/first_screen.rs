/* first_screen.rs
 *
 * Copyright 2026 Niklas Hoffmann
 *
 * This program is free software: you can redistribute it and/or modify
 * it under the terms of the GNU General Public License as published by
 * the Free Software Foundation, either version 3 of the License, or
 * (at your option) any later version.
 *
 * This program is distributed in the hope that it will be useful,
 * but WITHOUT ANY WARRANTY; without even the implied warranty of
 * MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE.  See the
 * GNU General Public License for more details.
 *
 * You should have received a copy of the GNU General Public License
 * along with this program.  If not, see <https://www.gnu.org/licenses/>.
 *
 * SPDX-License-Identifier: GPL-3.0-or-later
 */

// Which rows of the Transactions tab get their widgets later, free of GTK
// so it can be tested.
//
// When it gets new rows, a `GtkListView` asks for the widgets of about 200
// of them at once, however few fit on the screen, and building, styling and
// measuring them is most of what opening the tab costs. So the rows certainly
// below the screen wait: they keep their place with an empty widget, and
// the following frames build theirs, sooner if they are scrolled to (see
// `crate::transactions`). After that the list has the same widgets as if
// all had been built at once, so scrolling is not affected.

use std::time::Duration;

use kontofux_app::transaction_rows::Row;

/// How long a frame may build waiting rows: leaves most of it (16 ms at
/// 60 Hz) to input and drawing.
pub(crate) const FRAME_BUDGET: Duration = Duration::from_millis(5);

/// The least height of a row in pixels, on average over the rows from the
/// top: each day heading has a transaction below it, and the two are at
/// least twice this high.
pub(crate) const LEAST_ROW_HEIGHT: i32 = 40;

/// Whether the widgets of the row at `position` may wait for a later
/// frame: the rows above it alone fill the screen of a list scrolled down
/// by `offset` pixels that is at most `room` pixels high (0: not known
/// yet). Far down a long list no row waits, as its rows are higher than
/// the least.
pub(crate) fn can_wait(position: u32, room: i32, offset: f64) -> bool {
    room > 0 && f64::from(position) * f64::from(LEAST_ROW_HEIGHT) >= f64::from(room) + offset
}

/// The height (in pixels) a waiting row keeps free, about what it will
/// need: only the length of the scrollbar's slider depends on it.
pub(crate) fn height_of_waiting(row: &Row) -> i32 {
    match row {
        Row::Month(_) => 60,
        Row::Day(_) => 32,
        Row::Transaction(_) => 70,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_rows_certainly_below_the_screen_wait() {
        let cases = [
            ("the first row", 0, 800, 0.0, false),
            ("the last row that may be on the screen", 19, 800, 0.0, false),
            ("the first row below the screen", 20, 800, 0.0, true),
            ("the last row GTK asks for", 204, 800, 0.0, true),
            ("on a larger screen", 20, 1600, 0.0, false),
            ("scrolled down a little", 20, 800, 1.0, false),
            ("below a screen scrolled down a little", 23, 800, 120.0, true),
            ("a row on the screen of a long list scrolled far down", 1_540, 800, 100_000.0, false),
            ("the last row GTK asks for there", 1_660, 800, 100_000.0, false),
            ("a list without a size yet", 204, 0, 0.0, false),
            ("a size that can't be", 204, -1, 0.0, false),
        ];
        for (name, position, room, offset, waits) in cases {
            assert_eq!(can_wait(position, room, offset), waits, "{name}");
        }
    }
}
