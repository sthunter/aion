//! The recent levels as a strip of dots, see [`aion_engine::meter`].
//!
//! Two columns share a cell, the left one first. The strip is always as wide, so
//! that its time span does not depend on the terminal.

use aion_engine::master::decibels;
use aion_engine::meter::{COLUMNS, Reading};

use super::theme::Role;
use super::{Text, width};

/// The cells of a strip.
const CELLS: usize = COLUMNS / 2;

/// Anything below this is blank, in dBFS.
const FLOOR: f64 = -60.0;

/// How many heights there are above it. Full scale is the top of the last one.
const HEIGHTS: usize = 4;

/// The dots of the left and the right column of a cell from [`BLANK`] on, for
/// each height, from the bottom up.
const LEFT: [u32; HEIGHTS + 1] = [0, 0x40, 0x44, 0x46, 0x47];
const RIGHT: [u32; HEIGHTS + 1] = [0, 0x80, 0xa0, 0xb0, 0xb8];
const BLANK: u32 = 0x2800;

/// The same for both columns of a cell, where there is no Braille.
const ASCII: [char; HEIGHTS + 1] = [' ', '.', ':', '*', '#'];

/// The room for a label, unless a longer one needs more.
const LABEL_WIDTH: usize = 10;

/// The strip with a label, which is clean, and its time span. `None` if there is
/// no room for it.
pub fn row(label: &str, reading: &Reading, text: &Text) -> Option<String> {
    let span = reading.column.as_secs_f64() * COLUMNS as f64;
    let span = format!("   {span} s");
    let room = text.width.checked_sub(CELLS + width(&span))?;
    if room < LABEL_WIDTH {
        return None;
    }
    let label_width = (width(label) + 2).clamp(LABEL_WIDTH, room);
    let label = text.cut_to(label, label_width - 2);
    let padding = " ".repeat(label_width - width(&label));
    let strip = text.paint(
        Role::Visualizer,
        &cells(&reading.levels, text.style.unicode),
    );
    Some(format!("{label}{padding}{strip}{span}"))
}

/// [`CELLS`] cells for up to [`COLUMNS`] levels, from the left.
fn cells(levels: &[Option<f32>], unicode: bool) -> String {
    let cells = levels.chunks(2).map(|pair| {
        let [left, right] = [0, 1].map(|at| pair.get(at).map_or(0, |level| height(*level)));
        if left + right == 0 {
            // Some fonts draw a Braille cell without dots as empty circles.
            ' '
        } else if unicode {
            char::from_u32(BLANK + LEFT[left] + RIGHT[right]).unwrap_or(' ')
        } else {
            ASCII[left.max(right)]
        }
    });
    let cells = cells.chain(std::iter::repeat(' '));
    cells.take(CELLS).collect()
}

/// How many dots a level gets. No level looks like silence.
fn height(level: Option<f32>) -> usize {
    let above = decibels(level.unwrap_or(0.0).into()) - FLOOR;
    if above.is_nan() || above < 0.0 {
        return 0;
    }
    let part = above / -FLOOR * HEIGHTS as f64;
    (part as usize + 1).min(HEIGHTS)
}

#[cfg(test)]
mod tests;
