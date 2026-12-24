//! Mapping cells, ranges and selections through Spreadsheet structure changes.
//!
//! Deletion is deletion everywhere: a coordinate in a deleted row or column,
//! on a deleted Sheet, or pushed past the Sheet limit maps to `None`.

use rain_core::{CellRange, CellRef, MAX_COLUMNS, MAX_ROWS, StructureChange, StructureMove};

use crate::ui::grid::{GridCellPos, GridSelection, GridSelectionKind};

/// A mapped cell address after a structure change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappedCell {
    pub sheet: String,
    pub row: u32,
    pub col: u32,
}

/// Maps one 1-based axis position through a single insert or delete.
#[must_use]
pub fn shift_axis(value: u32, at: u32, count: u32, insert: bool, limit: u32) -> Option<u32> {
    if insert {
        if value >= at {
            let next = value.checked_add(count)?;
            (next <= limit).then_some(next)
        } else {
            Some(value)
        }
    } else {
        let end = at.saturating_add(count.saturating_sub(1));
        if value >= at && value <= end {
            None
        } else if value > end {
            Some(value - count)
        } else {
            Some(value)
        }
    }
}

/// Maps a Sheet name through renames and deletions.
#[must_use]
pub fn map_sheet(sheet: &str, structure: &StructureChange) -> Option<String> {
    let mut current = sheet.to_owned();
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current == *old => {
                current = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current == *deleted => {
                return None;
            }
            _ => {}
        }
    }
    Some(current)
}

fn outside_moved(sheet: &str, structure: &StructureChange) -> bool {
    structure
        .rows_or_columns_moved
        .iter()
        .any(|name| name == sheet)
        || structure.sheets_changed
}

/// Maps a 1-based cell through a structure change.
///
/// An outside edit has no move list to map through and counts as everything
/// having moved, so its position is unknown.
#[must_use]
pub fn map_position(
    sheet: &str,
    row: u32,
    col: u32,
    structure: &StructureChange,
) -> Option<MappedCell> {
    if structure.moves.is_empty() {
        return (!outside_moved(sheet, structure)).then(|| MappedCell {
            sheet: sheet.to_owned(),
            row,
            col,
        });
    }
    let mut current_sheet = sheet.to_owned();
    let mut row = row;
    let mut col = col;
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current_sheet == *old => {
                current_sheet = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current_sheet == *deleted => {
                return None;
            }
            StructureMove::InsertRows {
                sheet: moved,
                row: at,
                count,
            } if current_sheet == *moved => {
                row = shift_axis(row, *at, *count, true, MAX_ROWS)?;
            }
            StructureMove::DeleteRows {
                sheet: moved,
                row: at,
                count,
            } if current_sheet == *moved => {
                row = shift_axis(row, *at, *count, false, MAX_ROWS)?;
            }
            StructureMove::InsertColumns {
                sheet: moved,
                column: at,
                count,
            } if current_sheet == *moved => {
                col = shift_axis(col, *at, *count, true, MAX_COLUMNS)?;
            }
            StructureMove::DeleteColumns {
                sheet: moved,
                column: at,
                count,
            } if current_sheet == *moved => {
                col = shift_axis(col, *at, *count, false, MAX_COLUMNS)?;
            }
            _ => {}
        }
    }
    Some(MappedCell {
        sheet: current_sheet,
        row,
        col,
    })
}

/// Maps a 1-based cell address through a structure change.
#[must_use]
pub fn map_cell(
    sheet: &str,
    cell: CellRef,
    structure: &StructureChange,
) -> Option<(String, CellRef)> {
    let mapped = map_position(sheet, cell.row, cell.column, structure)?;
    Some((mapped.sheet, CellRef::new(mapped.row, mapped.col)))
}

/// Maps a range's two corners; both must survive.
#[must_use]
pub fn map_range(sheet: &str, range: CellRange, structure: &StructureChange) -> Option<CellRange> {
    let start = map_position(sheet, range.start.row, range.start.column, structure)?;
    let end = map_position(sheet, range.end.row, range.end.column, structure)?;
    Some(CellRange {
        start: CellRef::new(start.row, start.col),
        end: CellRef::new(end.row, end.col),
    })
}

/// Maps a 1-based row through row moves and Sheet moves.
#[must_use]
pub fn map_row(sheet: &str, row: u32, structure: &StructureChange) -> Option<(String, u32)> {
    if structure.moves.is_empty() {
        return (!outside_moved(sheet, structure)).then(|| (sheet.to_owned(), row));
    }
    let mut current_sheet = sheet.to_owned();
    let mut row = row;
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current_sheet == *old => {
                current_sheet = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current_sheet == *deleted => {
                return None;
            }
            StructureMove::InsertRows {
                sheet: moved,
                row: at,
                count,
            } if current_sheet == *moved => {
                row = shift_axis(row, *at, *count, true, MAX_ROWS)?;
            }
            StructureMove::DeleteRows {
                sheet: moved,
                row: at,
                count,
            } if current_sheet == *moved => {
                row = shift_axis(row, *at, *count, false, MAX_ROWS)?;
            }
            _ => {}
        }
    }
    Some((current_sheet, row))
}

/// Maps a 1-based column through column moves and Sheet moves.
#[must_use]
pub fn map_col(sheet: &str, col: u32, structure: &StructureChange) -> Option<(String, u32)> {
    if structure.moves.is_empty() {
        return (!outside_moved(sheet, structure)).then(|| (sheet.to_owned(), col));
    }
    let mut current_sheet = sheet.to_owned();
    let mut col = col;
    for movement in &structure.moves {
        match movement {
            StructureMove::RenameSheet { sheet: old, name } if current_sheet == *old => {
                current_sheet = name.clone();
            }
            StructureMove::DeleteSheet { sheet: deleted } if current_sheet == *deleted => {
                return None;
            }
            StructureMove::InsertColumns {
                sheet: moved,
                column: at,
                count,
            } if current_sheet == *moved => {
                col = shift_axis(col, *at, *count, true, MAX_COLUMNS)?;
            }
            StructureMove::DeleteColumns {
                sheet: moved,
                column: at,
                count,
            } if current_sheet == *moved => {
                col = shift_axis(col, *at, *count, false, MAX_COLUMNS)?;
            }
            _ => {}
        }
    }
    Some((current_sheet, col))
}

/// Carries a grid selection through a structure change.
///
/// A deleted or off-Sheet corner keeps its clamped original place so the view
/// still has a valid selection.
#[must_use]
pub fn map_selection(
    sheet: &str,
    selection: GridSelection,
    structure: &StructureChange,
) -> GridSelection {
    if structure.moves.is_empty() {
        return selection;
    }
    match selection.kind {
        GridSelectionKind::Rows => {
            let anchor_row = selection.anchor.row as u32 + 1;
            let focus_row = selection.focus.row as u32 + 1;
            let row_a = map_row(sheet, anchor_row, structure)
                .map(|(_, row)| row)
                .unwrap_or(anchor_row)
                .min(MAX_ROWS);
            let row_f = map_row(sheet, focus_row, structure)
                .map(|(_, row)| row)
                .unwrap_or(focus_row)
                .min(MAX_ROWS);
            GridSelection {
                anchor: GridCellPos::new(row_a as usize - 1, 0),
                focus: GridCellPos::new(row_f as usize - 1, 0),
                kind: GridSelectionKind::Rows,
            }
        }
        GridSelectionKind::Columns => {
            let anchor_col = selection.anchor.col as u32 + 1;
            let focus_col = selection.focus.col as u32 + 1;
            let col_a = map_col(sheet, anchor_col, structure)
                .map(|(_, col)| col)
                .unwrap_or(anchor_col)
                .min(MAX_COLUMNS);
            let col_f = map_col(sheet, focus_col, structure)
                .map(|(_, col)| col)
                .unwrap_or(focus_col)
                .min(MAX_COLUMNS);
            GridSelection {
                anchor: GridCellPos::new(0, col_a as usize - 1),
                focus: GridCellPos::new(0, col_f as usize - 1),
                kind: GridSelectionKind::Columns,
            }
        }
        GridSelectionKind::Cells => {
            let map_corner = |row: usize, col: usize| {
                let row1 = row as u32 + 1;
                let col1 = col as u32 + 1;
                let mapped = map_position(sheet, row1, col1, structure);
                let mapped_row = mapped.as_ref().map_or(row1, |m| m.row).min(MAX_ROWS);
                let mapped_col = mapped.as_ref().map_or(col1, |m| m.col).min(MAX_COLUMNS);
                GridCellPos::new(mapped_row as usize - 1, mapped_col as usize - 1)
            };
            GridSelection {
                anchor: map_corner(selection.anchor.row, selection.anchor.col),
                focus: map_corner(selection.focus.row, selection.focus.col),
                kind: GridSelectionKind::Cells,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rain_core::StructureMove;

    fn structure(moves: Vec<StructureMove>) -> StructureChange {
        StructureChange {
            rows_or_columns_moved: Vec::new(),
            sheets_changed: false,
            moves,
            rewritten_ranges: Vec::new(),
        }
    }

    #[test]
    fn cells_ranges_and_selections_share_one_set_of_edges() {
        let st = structure(vec![
            StructureMove::RenameSheet {
                sheet: "Old".into(),
                name: "New".into(),
            },
            StructureMove::InsertRows {
                sheet: "New".into(),
                row: 2,
                count: 1,
            },
            StructureMove::DeleteColumns {
                sheet: "New".into(),
                column: 3,
                count: 1,
            },
        ]);
        let mapped = map_position("Old", 2, 2, &st).unwrap();
        assert_eq!(
            (mapped.sheet.as_str(), mapped.row, mapped.col),
            ("New", 3, 2)
        );
        assert!(map_position("Old", 1, 3, &st).is_none());
        assert_eq!(
            map_range("Old", CellRange::parse_a1("A1:B2").unwrap(), &st),
            Some(CellRange::parse_a1("A1:B3").unwrap())
        );
        assert!(map_range("Old", CellRange::parse_a1("B1:C2").unwrap(), &st).is_none());
        let selection = map_selection(
            "Old",
            GridSelection::cells(GridCellPos::new(0, 2), GridCellPos::new(1, 1)),
            &st,
        );
        assert_eq!(selection.anchor, GridCellPos::new(0, 2));
        assert_eq!(selection.focus, GridCellPos::new(2, 1));

        let delete_sheet = structure(vec![StructureMove::DeleteSheet {
            sheet: "Gone".into(),
        }]);
        assert!(map_sheet("Gone", &delete_sheet).is_none());
        assert!(map_cell("Gone", CellRef::new(1, 1), &delete_sheet).is_none());

        let outside = StructureChange {
            rows_or_columns_moved: vec!["Data".into()],
            sheets_changed: true,
            moves: Vec::new(),
            rewritten_ranges: Vec::new(),
        };
        assert!(map_position("Data", 1, 1, &outside).is_none());
        let selection = GridSelection::single(2, 3);
        assert_eq!(map_selection("Data", selection, &outside), selection);

        let overflow = structure(vec![StructureMove::InsertRows {
            sheet: "S".into(),
            row: 1,
            count: 3,
        }]);
        assert!(map_position("S", MAX_ROWS, 1, &overflow).is_none());
        assert_eq!(shift_axis(4, 2, 2, true, MAX_ROWS), Some(6));
        assert_eq!(shift_axis(2, 2, 2, false, MAX_ROWS), None);
        assert_eq!(shift_axis(4, 2, 2, false, MAX_ROWS), Some(2));
    }
}
