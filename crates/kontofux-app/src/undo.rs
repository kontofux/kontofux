/* undo.rs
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

// The bookkeeping of "Undo" (`App::mutate_with_undo` and `undo`), free of
// the application's state so it can be unit tested.
//
// Only the newest undoable change can be undone, and only while nothing
// else changed since: undoing restores the database as it was before, which
// would silently drop a later change. So the version kept for undoing (the
// snapshot) is needed only until the next change, the next undoable change
// or the toast going away, whichever comes first; it is dropped then. A
// point whose snapshot a later change dropped is kept (token and
// generation, no data), so that its toast's "Undo" still explains why it
// can't (`UndoOutcome::Outdated`). So does the toast of a point a newer
// one replaced: it may still be the one on screen, with the newer toast
// waiting behind it.

/// Names one undoable change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UndoToken(u64);

/// What undoing did, or why it couldn't.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UndoOutcome {
    Restored,
    /// Something else changed since; undoing would lose that.
    Outdated,
    /// Nothing to undo any more (undone already, expired or locked).
    Gone,
}

/// The newest undoable change; `S` is the snapshot of the data before it.
#[derive(Debug)]
pub struct UndoState<S> {
    point: Option<Point<S>>,
    /// The token handed out last.
    last_token: u64,
}

impl<S> Default for UndoState<S> {
    fn default() -> Self {
        UndoState { point: None, last_token: 0 }
    }
}

#[derive(Debug)]
struct Point<S> {
    token: u64,
    /// The data's generation right after the change: undoing is only right
    /// while it is still the current one.
    generation: u64,
    /// `None` once a later change made it unusable.
    before: Option<S>,
}

impl<S> UndoState<S> {
    /// Records the change that brought the data to `generation`, with the
    /// data as it was `before`; replaces (and drops) the previous point.
    pub fn record(&mut self, generation: u64, before: S) -> UndoToken {
        self.last_token += 1;
        self.point = Some(Point { token: self.last_token, generation, before: Some(before) });
        UndoToken(self.last_token)
    }

    /// The data reached `generation`: a snapshot from before an older one
    /// can never be restored, so it is dropped.
    pub fn changed(&mut self, generation: u64) {
        if let Some(point) = &mut self.point {
            if point.generation != generation {
                point.before = None;
            }
        }
    }

    /// The snapshot to restore for undoing the change `token` while the
    /// data is at `generation`; why not, if it can't be undone. Either way
    /// the point is used up, unless `token` isn't the newest one: a newer
    /// undoable change came after it (`Outdated`, the newer point stays).
    pub fn undo(&mut self, token: UndoToken, generation: u64) -> Result<S, UndoOutcome> {
        if token.0 < self.last_token {
            return Err(UndoOutcome::Outdated);
        }
        match self.point.take() {
            None => Err(UndoOutcome::Gone),
            Some(point) if point.token != token.0 => {
                self.point = Some(point);
                Err(UndoOutcome::Gone)
            }
            Some(Point { generation: changed, before: Some(before), .. }) if changed == generation => Ok(before),
            Some(_) => Err(UndoOutcome::Outdated),
        }
    }

    /// Drops the point of `token` (its toast went away, or none was
    /// offered); a newer point stays.
    pub fn forget(&mut self, token: UndoToken) {
        if self.point.as_ref().is_some_and(|point| point.token == token.0) {
            self.point = None;
        }
    }

    /// Drops whatever point there is (the data went away).
    pub fn clear(&mut self) {
        self.point = None;
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    /// A snapshot whose life the tests can watch: kept while the state
    /// holds a clone of it.
    fn snapshot() -> Rc<u32> {
        Rc::new(0)
    }

    fn held(snapshot: &Rc<u32>) -> bool {
        Rc::strong_count(snapshot) > 1
    }

    #[test]
    fn undoing_the_newest_change_restores_its_snapshot_once() {
        let mut state = UndoState::default();
        let before = snapshot();
        let token = state.record(5, Rc::clone(&before));

        let restored = state.undo(token, 5).unwrap();

        assert!(Rc::ptr_eq(&restored, &before));
        drop(restored);
        assert!(!held(&before));
        assert_eq!(state.undo(token, 5), Err(UndoOutcome::Gone), "used up");
    }

    #[test]
    fn a_later_change_drops_the_snapshot_but_undo_still_says_outdated() {
        let mut state = UndoState::default();
        let before = snapshot();
        let token = state.record(5, Rc::clone(&before));

        state.changed(5);
        assert!(held(&before), "the change itself keeps it");
        state.changed(6);

        assert!(!held(&before));
        assert_eq!(state.undo(token, 6), Err(UndoOutcome::Outdated));
        assert_eq!(state.undo(token, 6), Err(UndoOutcome::Gone), "said once");
    }

    #[test]
    fn undoing_after_another_change_is_outdated_even_before_it_was_reported() {
        let mut state = UndoState::default();
        let token = state.record(5, snapshot());

        assert_eq!(state.undo(token, 7), Err(UndoOutcome::Outdated));
    }

    #[test]
    fn forgetting_drops_the_snapshot_and_ignores_older_tokens() {
        let mut state = UndoState::default();
        let (first, second) = (snapshot(), snapshot());
        let old = state.record(1, Rc::clone(&first));
        let new = state.record(2, Rc::clone(&second));

        state.forget(old);
        assert!(held(&second), "the newer point stays");
        state.forget(new);

        assert!(!held(&second));
        assert_eq!(state.undo(new, 2), Err(UndoOutcome::Gone));
    }

    #[test]
    fn a_newer_point_replaces_the_older_one() {
        let mut state = UndoState::default();
        let (first, second) = (snapshot(), snapshot());
        let old = state.record(1, Rc::clone(&first));
        let new = state.record(2, Rc::clone(&second));

        assert!(!held(&first));
        assert_ne!(old, new);
        assert_eq!(state.undo(old, 2), Err(UndoOutcome::Outdated), "its toast may still show");
        assert!(held(&second), "an old token leaves the newer point alone");
        assert!(Rc::ptr_eq(&state.undo(new, 2).unwrap(), &second));
    }

    #[test]
    fn a_replaced_point_stays_outdated_after_the_newer_one_went_away() {
        let mut state = UndoState::default();
        let old = state.record(1, snapshot());
        let new = state.record(2, snapshot());

        state.forget(new);

        assert_eq!(state.undo(old, 2), Err(UndoOutcome::Outdated));
    }

    #[test]
    fn clearing_drops_everything_and_tokens_keep_counting() {
        let mut state = UndoState::default();
        let before = snapshot();
        let token = state.record(1, Rc::clone(&before));

        state.clear();

        assert!(!held(&before));
        assert_eq!(state.undo(token, 1), Err(UndoOutcome::Gone));
        assert_ne!(state.record(1, snapshot()), token, "a token is never handed out twice");
    }
}
