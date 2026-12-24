//! Checked conversions between zero-based grid positions and 1-based cell references.

use rain_core::{CellRange, CellRef, MAX_COLUMNS, MAX_ROWS};

use crate::ui::grid::GridCellPos;

/// Converts a zero-based grid position to a 1-based cell reference inside Sheet limits.
#[must_use]
pub fn cell_ref(row0: usize, col0: usize) -> Option<CellRef> {
    let row = u32::try_from(row0).ok()?.checked_add(1)?;
    let column = u32::try_from(col0).ok()?.checked_add(1)?;
    (row <= MAX_ROWS && column <= MAX_COLUMNS).then(|| CellRef::new(row, column))
}

/// Clamps a grid position to the Sheet and returns its cell reference.
#[must_use]
pub fn clamped_cell_ref(row0: usize, col0: usize) -> CellRef {
    let row = row0.min((MAX_ROWS - 1) as usize);
    let col = col0.min((MAX_COLUMNS - 1) as usize);
    match (u32::try_from(row + 1), u32::try_from(col + 1)) {
        (Ok(row), Ok(column)) => CellRef::new(row, column),
        _ => CellRef::new(1, 1),
    }
}

/// Converts a 1-based cell reference to a zero-based grid position.
#[must_use]
pub fn grid_pos(cell: CellRef) -> GridCellPos {
    GridCellPos::new(
        usize::try_from(cell.row.saturating_sub(1)).unwrap_or(0),
        usize::try_from(cell.column.saturating_sub(1)).unwrap_or(0),
    )
}

/// Converts a cell position and grid selection to a checked range.
#[must_use]
pub fn grid_range(top: usize, bottom: usize, left: usize, right: usize) -> Option<CellRange> {
    CellRange::new(
        cell_ref(top.min(bottom), left.min(right))?,
        cell_ref(bottom.max(top), right.max(left))?,
    )
    .ok()
}

/// Clamps a grid rectangle to Sheet limits and returns its range.
#[must_use]
pub fn clamped_grid_range(top: usize, bottom: usize, left: usize, right: usize) -> CellRange {
    CellRange {
        start: clamped_cell_ref(top.min(bottom), left.min(right)),
        end: clamped_cell_ref(bottom.max(top), right.max(left)),
    }
}

/// Converts a zero-based row or column index to its 1-based position within limits.
#[must_use]
pub fn axis_index(index0: usize, limit: u32) -> Option<u32> {
    let value = u32::try_from(index0).ok()?.checked_add(1)?;
    (value <= limit).then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checked_conversions_reject_and_clamp_past_sheet_limits() {
        assert_eq!(cell_ref(0, 0), Some(CellRef::new(1, 1)));
        assert!(cell_ref(MAX_ROWS as usize, 0).is_none());
        assert!(cell_ref(0, MAX_COLUMNS as usize).is_none());
        assert_eq!(
            clamped_cell_ref(usize::MAX, usize::MAX),
            CellRef::new(MAX_ROWS, MAX_COLUMNS)
        );
        assert_eq!(grid_pos(CellRef::new(3, 4)), GridCellPos::new(2, 3));
        assert_eq!(
            grid_range(0, 1, 2, 3),
            Some(CellRange::new(CellRef::new(1, 3), CellRef::new(2, 4)).unwrap())
        );
        assert!(grid_range(usize::MAX, 0, 0, 0).is_none());
        assert_eq!(axis_index(0, MAX_COLUMNS), Some(1));
        assert!(axis_index(MAX_COLUMNS as usize, MAX_COLUMNS).is_none());
    }
}
