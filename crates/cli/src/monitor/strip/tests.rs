use std::time::Duration;

use super::super::Size;
use super::super::tests::{ASCII as PLAIN, UNICODE};
use super::*;

fn level(db: f64) -> Option<f32> {
    Some(10f64.powf(db / 20.0) as f32)
}

#[test]
fn known_levels_have_known_heights() {
    let expected = [
        (f64::NEG_INFINITY, 0),
        (-90.0, 0),
        (-60.1, 0),
        (-59.9, 1),
        (-45.1, 1),
        (-44.9, 2),
        (-30.1, 2),
        (-29.9, 3),
        (-15.1, 3),
        (-14.9, 4),
        // What the limiter lets through, full scale, and more than there can be.
        (-1.0, 4),
        (0.0, 4),
        (40.0, 4),
    ];
    for (db, dots) in expected {
        assert_eq!(height(level(db), &SOUND), dots, "{db} dBFS");
    }
    assert_eq!(height(None, &SOUND), 0);
    assert_eq!(height(Some(f32::NAN), &SOUND), 0);
}

#[test]
fn the_mix_distinguishes_louder_levels() {
    for (dots, db) in [(1, -60.0), (2, -26.0), (3, -17.0), (4, -10.0)] {
        assert_eq!(height(level(db - 0.1), &MIX), dots - 1);
        assert_eq!(height(level(db), &MIX), dots);
    }
    assert_eq!(height(None, &MIX), 0);
    assert_eq!(height(Some(f32::NAN), &MIX), 0);
}

/// Dots are numbered 1, 2, 3 and 7 down the left column, and 4, 5, 6 and 8 down
/// the right one. Dot n is bit n - 1.
#[test]
fn the_left_column_comes_first_and_dots_fill_from_the_bottom() {
    let dots = |numbers: &[u32]| {
        let bits = numbers.iter().map(|number| 1 << (number - 1)).sum::<u32>();
        char::from_u32(0x2800 + bits).unwrap()
    };
    let of = |height: usize| (height > 0).then(|| level(-67.5 + 15.0 * height as f64).unwrap());
    for left in 0..=4 {
        for right in 0..=4 {
            let mut numbers = [7, 3, 2, 1][..left].to_vec();
            numbers.extend(&[8, 6, 5, 4][..right]);
            let expected = if numbers.is_empty() {
                ' '
            } else {
                dots(&numbers)
            };
            let strip = cells(&[of(left), of(right)], true, &SOUND);
            assert_eq!(strip.chars().next(), Some(expected), "{left} {right}");
            assert_eq!(width(&strip), CELLS);
        }
    }
}

#[test]
fn an_odd_number_of_columns_leaves_the_last_right_half_blank() {
    let loud = level(-3.0);
    for count in 0..=COLUMNS {
        let strip = cells(&vec![loud; count], true, &SOUND);
        let expected = "⣿".repeat(count / 2) + if count % 2 == 1 { "⡇" } else { "" };
        assert_eq!(strip.trim_end(), expected);
        assert_eq!(strip.chars().count(), CELLS);
        // Without Braille, a cell shows the louder half.
        let strip = cells(&vec![loud; count], false, &SOUND);
        assert_eq!(strip.trim_end(), "#".repeat(count.div_ceil(2)));
        assert_eq!(strip.chars().count(), CELLS);
    }
}

#[test]
fn a_transient_is_one_column_and_shows_in_ascii_too() {
    let mut levels = vec![Some(0.0); 8];
    levels[3] = level(-5.0);
    assert_eq!(cells(&levels, true, &SOUND).trim_end(), " ⢸");
    assert_eq!(cells(&levels, false, &SOUND).trim_end(), " #");
    let steps = [-70.0, -50.0, -40.0, -20.0, -10.0].map(level);
    let pairs: Vec<_> = steps.into_iter().flat_map(|db| [db, None]).collect();
    assert_eq!(cells(&pairs, false, &SOUND).trim_end(), " .:*#");
}

/// The same time scale for both.
#[test]
fn a_short_decay_and_a_longer_one_look_different() {
    let decay = |seconds: f64| {
        let columns = 0..COLUMNS;
        let levels = columns.map(|column| level(-6.0 - 60.0 * column as f64 * 0.05 / seconds));
        cells(&levels.collect::<Vec<_>>(), true, &SOUND)
    };
    assert_eq!(decay(0.3).trim_end(), "⣷⣦⣀");
    assert_eq!(decay(1.2).trim_end(), "⣿⣿⣶⣶⣶⣤⣤⣤⣀⣀⣀");
}

#[test]
fn the_row_names_the_time_span() {
    let size = Size {
        width: 60,
        height: 24,
    };
    for (column, span) in [(50, "2 s"), (100, "4 s"), (800, "32 s")] {
        let reading = Reading {
            sound: None,
            levels: vec![level(-3.0); COLUMNS],
            column: Duration::from_millis(column),
            is_live: true,
        };
        let row = |style| row("Mix", &reading, &Text::new(size, style)).unwrap();
        assert_eq!(
            row(*UNICODE),
            format!("Mix       {}   {span}", "⣿".repeat(20))
        );
        assert_eq!(
            row(*PLAIN),
            format!("Mix       {}   {span}", "#".repeat(20))
        );
    }
}
