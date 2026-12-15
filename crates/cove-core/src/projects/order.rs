//! The order of columns and cards: sortable positions with gaps (E21.1).
//!
//! Every row of an ordered table has an integer `position`; the order is `(position, id)`. Fresh rows
//! are [`POSITION_GAP`] apart. Putting a row between two neighbours gives it the middle of their
//! positions; when they are adjacent (no integer left between them, or equal) the whole parent is
//! renumbered, [`POSITION_GAP`] apart, **in the same transaction** and the middle is taken again. A move
//! reads its neighbours and writes the new position inside one write transaction, and write
//! transactions of the store run one after the other, so concurrent moves are applied in some order and
//! each lands exactly where it asked relative to its neighbours at that moment; two moves can never
//! interleave inside each other, produce two rows at one place that disagree, or lose a row. A move that
//! names a neighbour that has left the parent meanwhile is refused as stale instead of guessing.

use cove_store::StoreError;
use cove_store::WriteTx;
use cove_store::projects::{self as store, Ordered, POSITION_GAP, Spot};

use crate::error::{Error, codes};

/// The largest absolute position that is handed out; beyond it the parent is renumbered.
const LIMIT: i64 = 1 << 60;

/// Where in its parent a row goes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Slot<T> {
    /// After every other row.
    #[default]
    Bottom,
    /// Before every other row.
    Top,
    /// Directly after this row.
    After(T),
    /// Directly before this row.
    Before(T),
}

impl<T: Copy> Slot<T> {
    /// The slot between the row a client saw directly `above` and the one directly `below` the place it
    /// dropped on: after `above` when given, else before `below`, else at the bottom (an empty parent).
    pub fn between(above: Option<T>, below: Option<T>) -> Self {
        match (above, below) {
            (Some(above), _) => Self::After(above),
            (None, Some(below)) => Self::Before(below),
            (None, None) => Self::Bottom,
        }
    }

    pub(crate) fn map<U>(self, f: impl Fn(T) -> U) -> Slot<U> {
        match self {
            Self::Bottom => Slot::Bottom,
            Self::Top => Slot::Top,
            Self::After(id) => Slot::After(f(id)),
            Self::Before(id) => Slot::Before(f(id)),
        }
    }
}

fn stale() -> Error {
    Error::conflict(codes::STALE_BOARD)
}

fn from_store(error: StoreError) -> Error {
    error.into()
}

/// The position for a row of `parent` that goes to `slot`, leaving out the row `moving` (0 for a new row).
/// Renumbers the parent first when there is no room.
///
/// Errors: `Conflict` [`codes::STALE_BOARD`] when the slot names a row that is not in `parent`;
/// `Invalid` on `position` when it names the moving row itself.
pub(crate) async fn position_for(
    tx: &mut WriteTx,
    table: Ordered,
    parent: i64,
    moving: i64,
    slot: Slot<i64>,
) -> Result<i64, Error> {
    for _ in 0..2 {
        let (lo, hi): (Option<Spot>, Option<Spot>) = match slot {
            Slot::Bottom => (
                store::last_spot(&mut *tx, table, parent, moving)
                    .await
                    .map_err(from_store)?,
                None,
            ),
            Slot::Top => (
                None,
                store::first_spot(&mut *tx, table, parent, moving)
                    .await
                    .map_err(from_store)?,
            ),
            Slot::After(other) | Slot::Before(other) => {
                if other == moving {
                    return Err(Error::invalid("position", codes::INVALID));
                }
                let at = store::spot_of(&mut *tx, table, parent, other)
                    .await
                    .map_err(from_store)?
                    .ok_or_else(stale)?;
                if matches!(slot, Slot::After(_)) {
                    let next = store::spot_after(&mut *tx, table, parent, at, moving)
                        .await
                        .map_err(from_store)?;
                    (Some(at), next)
                } else {
                    let previous = store::spot_before(&mut *tx, table, parent, at, moving)
                        .await
                        .map_err(from_store)?;
                    (previous, Some(at))
                }
            }
        };
        let fit = match (lo, hi) {
            (None, None) => Some(POSITION_GAP),
            (Some((low, _)), None) => Some(low + POSITION_GAP).filter(|p| *p <= LIMIT),
            (None, Some((high, _))) => Some(high - POSITION_GAP).filter(|p| *p >= -LIMIT),
            (Some((low, _)), Some((high, _))) => (high - low >= 2).then(|| low + (high - low) / 2),
        };
        if let Some(position) = fit {
            return Ok(position);
        }
        store::renumber(tx, table, parent).await.map_err(from_store)?;
    }
    Err(Error::Internal)
}
