//! Laying items out: a grid, a row, a column, or a flow (rows that wrap). Used for new items given no position and
//! by `velm_arrange_items`.

use crate::answer::{Failure, Outcome};
use crate::args::Obj;

pub const KINDS: &[&str] = &["grid", "row", "column", "flow"];
pub const DEFAULT_GAP: f64 = 40.0;
const DEFAULT_FLOW_WIDTH: f64 = 2000.0;

/// How to lay a set of boxes out, and where the top-left corner of the result goes.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Arrangement {
    pub kind: Kind,
    pub gap: f64,
    /// The top-left corner of the laid-out group, when the caller fixes it.
    pub origin: Option<(f64, f64)>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Kind {
    /// `columns` per row (`None`: about square).
    Grid { columns: Option<usize> },
    Row,
    Column,
    /// Left to right, wrapping before `width`.
    Flow { width: f64 },
}

impl Default for Arrangement {
    fn default() -> Self {
        Self { kind: Kind::Grid { columns: None }, gap: DEFAULT_GAP, origin: None }
    }
}

/// Reads `{type, columns, gap, x, y, max_width}` (every field optional; `x, y` together).
pub fn read(spec: &Obj<'_>) -> Outcome<Arrangement> {
    spec.allow(&["type", "columns", "gap", "x", "y", "max_width"])?;
    let columns = spec.int_in("columns", 1, 100)?.map(|n| n as usize);
    let kind = match spec.choice("type", KINDS)?.unwrap_or("grid") {
        "row" => Kind::Row,
        "column" => Kind::Column,
        "flow" => Kind::Flow { width: spec.num_in("max_width", 100.0, 100_000.0)?.unwrap_or(DEFAULT_FLOW_WIDTH) },
        _ => Kind::Grid { columns },
    };
    if columns.is_some() && !matches!(kind, Kind::Grid { .. }) {
        return Err(Failure::new(format!("{} applies only to a grid.", spec.path_of("columns"))));
    }
    Ok(Arrangement {
        kind,
        gap: spec.num_in("gap", 0.0, 10_000.0)?.unwrap_or(DEFAULT_GAP),
        origin: point(spec, "x", "y")?,
    })
}

/// `x` and `y` together, or neither.
pub fn point(spec: &Obj<'_>, x: &str, y: &str) -> Outcome<Option<(f64, f64)>> {
    match (spec.num_in(x, -1e9, 1e9)?, spec.num_in(y, -1e9, 1e9)?) {
        (Some(x), Some(y)) => Ok(Some((x, y))),
        (None, None) => Ok(None),
        _ => Err(Failure::new(format!(
            "{}: give both {x} and {y}, or neither.",
            if spec.path().is_empty() { "The arguments" } else { spec.path() }
        ))),
    }
}

pub fn centred(sizes: &[(f64, f64)], kind: Kind, centres: &mut [(f64, f64)]) {
    let widest = sizes.iter().map(|size| size.0).fold(0.0, f64::max);
    let highest = sizes.iter().map(|size| size.1).fold(0.0, f64::max);
    for (centre, size) in centres.iter_mut().zip(sizes) {
        match kind {
            Kind::Row => centre.1 += (highest - size.1) / 2.0,
            Kind::Column => centre.0 += (widest - size.0) / 2.0,
            _ => {}
        }
    }
}

/// The centres of `sizes` laid out from `origin` (top-left), in order.
pub fn place(sizes: &[(f64, f64)], kind: Kind, gap: f64, origin: (f64, f64)) -> Vec<(f64, f64)> {
    let (ox, oy) = origin;
    match kind {
        Kind::Row => {
            let mut x = ox;
            sizes
                .iter()
                .map(|(w, h)| {
                    let centre = (x + w / 2.0, oy + h / 2.0);
                    x += w + gap;
                    centre
                })
                .collect()
        }
        Kind::Column => {
            let mut y = oy;
            sizes
                .iter()
                .map(|(w, h)| {
                    let centre = (ox + w / 2.0, y + h / 2.0);
                    y += h + gap;
                    centre
                })
                .collect()
        }
        Kind::Flow { width } => {
            let (mut x, mut y, mut row_height) = (ox, oy, 0.0f64);
            sizes
                .iter()
                .map(|(w, h)| {
                    if x > ox && x + w > ox + width {
                        x = ox;
                        y += row_height + gap;
                        row_height = 0.0;
                    }
                    let centre = (x + w / 2.0, y + h / 2.0);
                    x += w + gap;
                    row_height = row_height.max(*h);
                    centre
                })
                .collect()
        }
        Kind::Grid { columns } => {
            let n = sizes.len();
            let columns = columns.unwrap_or_else(|| ((n as f64).sqrt().ceil() as usize).max(1)).max(1);
            let rows = n.div_ceil(columns);
            let mut widths = vec![0.0f64; columns];
            let mut heights = vec![0.0f64; rows];
            for (i, (w, h)) in sizes.iter().enumerate() {
                widths[i % columns] = widths[i % columns].max(*w);
                heights[i / columns] = heights[i / columns].max(*h);
            }
            let lefts: Vec<f64> = widths.iter().scan(ox, |x, w| {
                let left = *x;
                *x += w + gap;
                Some(left)
            }).collect();
            let tops: Vec<f64> = heights.iter().scan(oy, |y, h| {
                let top = *y;
                *y += h + gap;
                Some(top)
            }).collect();
            sizes
                .iter()
                .enumerate()
                .map(|(i, _)| {
                    let (c, r) = (i % columns, i / columns);
                    (lefts[c] + widths[c] / 2.0, tops[r] + heights[r] / 2.0)
                })
                .collect()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_grid_centres_each_box_in_its_cell() {
        let sizes = [(100.0, 100.0), (200.0, 50.0), (100.0, 100.0)];
        let centres = place(&sizes, Kind::Grid { columns: Some(2) }, 10.0, (0.0, 0.0));
        assert_eq!(centres, vec![(50.0, 50.0), (210.0, 50.0), (50.0, 160.0)]);
    }

    #[test]
    fn rows_columns_and_flows_advance_by_size_and_gap() {
        let sizes = [(100.0, 40.0), (50.0, 60.0)];
        assert_eq!(place(&sizes, Kind::Row, 10.0, (0.0, 0.0)), vec![(50.0, 20.0), (135.0, 30.0)]);
        assert_eq!(place(&sizes, Kind::Column, 10.0, (0.0, 0.0)), vec![(50.0, 20.0), (25.0, 80.0)]);
        let wrapped = place(&sizes, Kind::Flow { width: 120.0 }, 10.0, (0.0, 0.0));
        assert_eq!(wrapped, vec![(50.0, 20.0), (25.0, 80.0)]);
    }

    #[test]
    fn a_default_grid_is_about_square() {
        let centres = place(&[(10.0, 10.0); 5], Kind::Grid { columns: None }, 0.0, (0.0, 0.0));
        assert_eq!(centres[3], (5.0, 15.0));
    }
}
