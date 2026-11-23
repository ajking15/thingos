//! Geometry for the 6x2 logical homescreen widget grid on the 800x480 panel.
//!
//! Pixel constants here must stay in sync with the `Grid` global in `ui/main.slint`.

use superbird_protocol::WidgetSize;

pub const COLS: u8 = 6;
pub const ROWS: u8 = 2;

pub const CELL_W: f32 = 112.0;
pub const CELL_H: f32 = 138.0;
pub const GAP_X: f32 = 16.0;
pub const GAP_Y: f32 = 14.0;
/// Inner padding between a widget card's border and its rendered WidgetNode content.
pub const CARD_PADDING: f32 = 16.0;

/// A widget's footprint on the logical grid, in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub col: u8,
    pub row: u8,
    pub cols: u8,
    pub rows: u8,
}

impl Rect {
    pub fn new(col: u8, row: u8, size: WidgetSize) -> Self {
        Self {
            col,
            row,
            cols: size.cols(),
            rows: size.rows(),
        }
    }

    pub fn in_bounds(&self) -> bool {
        self.col as u16 + self.cols as u16 <= COLS as u16
            && self.row as u16 + self.rows as u16 <= ROWS as u16
    }

    pub fn overlaps(&self, other: &Rect) -> bool {
        self.col < other.col + other.cols
            && other.col < self.col + self.cols
            && self.row < other.row + other.rows
            && other.row < self.row + self.rows
    }
}

/// True when `candidate` is inside the grid and collides with none of `occupied`.
pub fn fits(candidate: &Rect, occupied: &[Rect]) -> bool {
    candidate.in_bounds() && occupied.iter().all(|o| !candidate.overlaps(o))
}

/// Every in-bounds origin for `size`, in reading order (row-major).
pub fn candidate_positions(size: WidgetSize) -> Vec<(u8, u8)> {
    let mut out = Vec::new();
    for row in 0..ROWS {
        for col in 0..COLS {
            if Rect::new(col, row, size).in_bounds() {
                out.push((col, row));
            }
        }
    }
    out
}

/// First free origin (reading order) where a widget of `size` fits.
pub fn first_free(size: WidgetSize, occupied: &[Rect]) -> Option<(u8, u8)> {
    candidate_positions(size)
        .into_iter()
        .find(|&(c, r)| fits(&Rect::new(c, r, size), occupied))
}

fn span(cells: u8, cell: f32, gap: f32) -> f32 {
    cells as f32 * cell + cells.saturating_sub(1) as f32 * gap
}

/// Outer card size in logical pixels.
pub fn card_px(size: WidgetSize) -> (f32, f32) {
    (span(size.cols(), CELL_W, GAP_X), span(size.rows(), CELL_H, GAP_Y))
}

/// Drawable content area (card minus padding) handed to the WidgetNode layout engine.
pub fn content_px(size: WidgetSize) -> (f32, f32) {
    let (w, h) = card_px(size);
    (w - 2.0 * CARD_PADDING, h - 2.0 * CARD_PADDING)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn card_sizes_match_original_homescreen() {
        assert_eq!(card_px(WidgetSize::Medium3x1), (368.0, 138.0));
        assert_eq!(card_px(WidgetSize::Banner6x1), (752.0, 138.0));
        assert_eq!(card_px(WidgetSize::Large3x2), (368.0, 290.0));
        assert_eq!(content_px(WidgetSize::Medium3x1), (336.0, 106.0));
    }

    #[test]
    fn bounds_and_overlap() {
        assert!(Rect::new(3, 0, WidgetSize::Medium3x1).in_bounds());
        assert!(!Rect::new(4, 0, WidgetSize::Medium3x1).in_bounds());
        assert!(!Rect::new(0, 1, WidgetSize::Large3x2).in_bounds());
        let a = Rect::new(0, 0, WidgetSize::Large3x2);
        assert!(a.overlaps(&Rect::new(2, 1, WidgetSize::Small2x1)));
        assert!(!a.overlaps(&Rect::new(3, 1, WidgetSize::Small2x1)));
    }

    #[test]
    fn first_free_skips_occupied_cells() {
        let occupied = [
            Rect::new(0, 0, WidgetSize::Medium3x1),
            Rect::new(3, 0, WidgetSize::Medium3x1),
        ];
        assert_eq!(first_free(WidgetSize::Small2x1, &occupied), Some((0, 1)));
        assert_eq!(first_free(WidgetSize::Large3x2, &occupied), None);
        assert_eq!(candidate_positions(WidgetSize::Banner6x1), vec![(0, 0), (0, 1)]);
    }
}
