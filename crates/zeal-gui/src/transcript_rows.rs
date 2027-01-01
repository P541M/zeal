//! Row heights of the drawn transcript, so that rows far from the view are not laid out
//! again on every frame. A run of far rows is drawn as one spacer.

use crate::state::{ChatBlock, WorkFold};
use crate::theme::GuiAppearance;

/// Anything that changes the height of every row, or moves rows by more than a screen.
#[derive(Clone, PartialEq)]
pub(crate) struct RowsKey {
    pub session: Option<String>,
    pub width: f32,
    pub appearance: GuiAppearance,
    pub compact_tools: bool,
    pub disclosed: (usize, usize),
}

/// Counts the rows behind closed "Worked for" rows and the open details. Closing one can
/// bring rows from several screens away into view, and their spacer would show for a frame.
pub(crate) fn disclosed(blocks: &[ChatBlock], folds: &[WorkFold]) -> (usize, usize) {
    let closed = folds.iter().filter(|fold| !fold.expanded);
    let open = blocks.iter().map(|block| match block {
        ChatBlock::Assistant {
            thinking_expanded, ..
        } => usize::from(*thinking_expanded),
        ChatBlock::ToolGroup(group) => {
            usize::from(group.expanded)
                + group.expanded_exploration_clusters.len()
                + group.items.iter().filter(|item| item.expanded).count()
        }
        ChatBlock::SubagentCard { expanded, .. } => usize::from(*expanded),
        ChatBlock::TurnSummary(turn) => usize::from(turn.expanded),
        ChatBlock::Recovery(recovery) => usize::from(recovery.details_expanded),
        _ => 0,
    });
    (closed.map(|fold| fold.blocks.len()).sum(), open.sum())
}

#[derive(Clone, Copy)]
struct Row {
    seq: u64,
    shape: u8,
    top: f32,
    height: f32,
}

#[derive(Default)]
pub(crate) struct TranscriptRows {
    key: Option<RowsKey>,
    rows: Vec<Option<Row>>,
}

impl TranscriptRows {
    pub(crate) fn begin_frame(&mut self, key: RowsKey, len: usize) {
        if self.key.as_ref() != Some(&key) {
            self.rows.clear();
            self.key = Some(key);
        }
        self.rows.resize(len, None);
    }

    /// Whether the row is more than a screen outside the view. A row that was never
    /// measured, or that now draws something else (`seq`, `shape`), is not.
    pub(crate) fn is_far(
        &self,
        idx: usize,
        seq: u64,
        shape: u8,
        scroll_y: f32,
        view_h: f32,
    ) -> bool {
        self.row(idx).is_some_and(|row| {
            row.seq == seq && row.shape == shape && outside(row, scroll_y, view_h)
        })
    }

    pub(crate) fn measured(&mut self, idx: usize, seq: u64, shape: u8, top: f32, height: f32) {
        if let Some(slot) = self.rows.get_mut(idx) {
            *slot = Some(Row {
                seq,
                shape,
                top,
                height,
            });
        }
    }

    /// For a row that draws nothing, such as one behind a closed "Worked for" row.
    pub(crate) fn forget(&mut self, idx: usize) {
        if let Some(slot) = self.rows.get_mut(idx) {
            *slot = None;
        }
    }

    /// Height of one spacer for the rows of `run`, `gap` apart.
    pub(crate) fn run_height(&self, run: &[usize], gap: f32) -> f32 {
        let heights = run.iter().filter_map(|&idx| self.row(idx));
        let (sum, count) = heights.fold((0.0, 0_usize), |(sum, n), row| (sum + row.height, n + 1));
        sum + gap * count.saturating_sub(1) as f32
    }

    /// Records where the spacer for `run` was laid out. Returns `true` if one of its rows
    /// turns out to be near the view, so that another frame has to draw it.
    pub(crate) fn run_moved(
        &mut self,
        run: &[usize],
        mut top: f32,
        gap: f32,
        scroll_y: f32,
        view_h: f32,
    ) -> bool {
        let mut near = false;
        for &idx in run {
            if let Some(row) = self.rows.get_mut(idx).and_then(Option::as_mut) {
                row.top = top;
                top += row.height + gap;
                near |= view_h > 0.0 && !outside(*row, scroll_y, view_h);
            }
        }
        near
    }

    fn row(&self, idx: usize) -> Option<Row> {
        self.rows.get(idx).copied().flatten()
    }
}

fn outside(row: Row, scroll_y: f32, view_h: f32) -> bool {
    view_h > 0.0 && (row.top + row.height < scroll_y - view_h || row.top > scroll_y + 2.0 * view_h)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(width: f32) -> RowsKey {
        RowsKey {
            session: Some("a".into()),
            width,
            appearance: GuiAppearance::default(),
            compact_tools: false,
            disclosed: (0, 0),
        }
    }

    /// Rows of 100 px, 10 px apart.
    fn measured(len: usize) -> TranscriptRows {
        let mut rows = TranscriptRows::default();
        rows.begin_frame(key(700.0), len);
        for idx in 0..len {
            rows.measured(idx, idx as u64, 0, idx as f32 * 110.0, 100.0);
        }
        rows
    }

    #[test]
    fn far_rows_are_hidden_and_near_or_unmeasured_rows_are_not() {
        let mut rows = measured(40);
        assert!(rows.is_far(0, 0, 0, 2000.0, 500.0));
        assert!(rows.is_far(39, 39, 0, 2000.0, 500.0));
        assert!(!rows.is_far(18, 18, 0, 2000.0, 500.0));
        assert!(!rows.is_far(0, 0, 0, 2000.0, 0.0), "no viewport yet");
        assert!(!rows.is_far(0, 7, 0, 2000.0, 500.0), "another message");
        rows.measured(0, 0, 0, 0.0, 5000.0);
        assert!(!rows.is_far(0, 0, 0, 2000.0, 500.0), "taller than the view");
        rows.forget(0);
        assert!(!rows.is_far(0, 0, 0, 2000.0, 500.0), "unmeasured");
    }

    #[test]
    fn folding_a_turn_leaves_no_height_behind_and_measures_again() {
        let mut rows = measured(5);
        let run = [0, 1, 2, 3, 4];
        assert_eq!(rows.run_height(&run, 10.0), 540.0);
        // Rows 1 to 3 go behind "Worked for", and the answer loses its reasoning.
        for idx in 1..4 {
            rows.forget(idx);
        }
        assert_eq!(rows.run_height(&run, 10.0), 210.0);
        assert!(!rows.is_far(4, 4, 1, 5000.0, 500.0), "the shape changed");
        assert!(!rows.is_far(2, 2, 0, 5000.0, 500.0), "opened again");
        // The row below moves up with the spacer, into view: draw another frame.
        assert!(!rows.run_moved(&run, 0.0, 10.0, 5000.0, 500.0));
        assert!(rows.run_moved(&run, 0.0, 10.0, 0.0, 500.0));
        assert!(rows.is_far(4, 4, 0, 5000.0, 500.0));
        assert!(!rows.is_far(4, 4, 0, 110.0, 500.0));
    }

    #[test]
    fn a_new_session_width_or_appearance_measures_again() {
        let mut rows = measured(3);
        rows.begin_frame(key(700.0), 4);
        assert!(rows.is_far(0, 0, 0, 5000.0, 500.0));
        rows.begin_frame(key(600.0), 4);
        assert!(!rows.is_far(0, 0, 0, 5000.0, 500.0));
    }

    #[test]
    fn opening_or_closing_a_row_measures_again() {
        let reasoning = |thinking_expanded| ChatBlock::Assistant {
            thinking: "why".into(),
            thinking_expanded,
            markdown: "text".into(),
            streaming: false,
        };
        let fold = |expanded| WorkFold {
            summary: 2,
            blocks: vec![0],
            answer: 1,
            expanded,
        };
        let open = disclosed(&[reasoning(true), reasoning(false)], &[fold(true)]);
        let detail_closed = disclosed(&[reasoning(false), reasoning(false)], &[fold(true)]);
        let fold_closed = disclosed(&[reasoning(true), reasoning(false)], &[fold(false)]);
        for changed in [detail_closed, fold_closed] {
            let mut rows = TranscriptRows::default();
            let at = |disclosed| RowsKey {
                disclosed,
                ..key(700.0)
            };
            rows.begin_frame(at(open), 3);
            rows.measured(0, 0, 0, 0.0, 100.0);
            rows.begin_frame(at(open), 3);
            assert!(rows.is_far(0, 0, 0, 5000.0, 500.0));
            rows.begin_frame(at(changed), 3);
            assert!(!rows.is_far(0, 0, 0, 5000.0, 500.0));
        }
    }
}
