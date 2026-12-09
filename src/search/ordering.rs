use crate::{
    board::Board,
    chess_move::{Move, MoveKind, PromotionPiece},
    piece::{Color, Piece, PieceKind},
    score::Score,
    search::{NodeInfo, correction::Corrections},
    square::Square,
};

/// How good each quiet move, by piece and target square, proved after one move
type Continuation = [[i16; 64]; 12];

pub struct MoveOrdering {
    killers: [[Option<Move>; 2]; Score::MAX_PLY as usize],
    // history is 32 KB. We store it in a box to avoid copying all values on move
    history: Box<[[[i32; 64]; 64]; 2]>,
    /// Continuation history: a [`Continuation`] for each move, by piece and target
    /// square, that came one or two plies before. 1.2 MB
    continuations: Box<[[Continuation; 64]; 12]>,
    /// The piece and target square of the move that led to each ply of the line being
    /// searched: `None` at the root and after a null move
    line: [Option<(Piece, Square)>; Score::MAX_PLY as usize + 2],
    pub(super) corrections: Corrections,
    /// While a node waits to key its quiet moves (see [`super::picker`]), each
    /// write to `history` and `continuations`. The node then takes the tables back to how
    /// they were as it started
    journal: Vec<Write>,
    /// The nodes waiting, on the line being searched
    waiting: u32,
}

/// A write to the tables of [`MoveOrdering`], by where it went, with the value it
/// overwrote
#[derive(Clone, Copy)]
enum Write {
    History {
        color: Color,
        from: Square,
        to: Square,
        old: i32,
    },
    Continuation {
        before: Piece,
        sq: Square,
        piece: Piece,
        to: Square,
        old: i16,
    },
}

impl MoveOrdering {
    const NOISY_BASE: i32 = 2_000_000;
    const KILLER_BASE: i32 = 1_000_000;
    /// Rook and bishop promotions come after every quiet move: a queen does all they do,
    /// and the knight's moves are the only ones it lacks
    const UNDERPROMOTION_BASE: i32 = -2_000_000;
    /// Only for the order of captures and promotions
    const VALUES: [i32; 6] = [100, 320, 330, 500, 900, 0];
    pub(super) const MAX_BONUS: i32 = 16_384;

    pub fn new() -> Self {
        Self {
            killers: [[None; 2]; Score::MAX_PLY as usize],
            history: Box::new([[[0; 64]; 64]; 2]),
            continuations: vec![[[[0; 64]; 12]; 64]; 12]
                .into_boxed_slice()
                .try_into()
                .expect("12 pieces"),
            line: [None; Score::MAX_PLY as usize + 2],
            corrections: Corrections::new(),
            journal: Vec::new(),
            waiting: 0,
        }
    }

    pub fn new_search(&mut self) {
        let (history, continuations) = self.tables();
        history.iter_mut().for_each(|bonus| *bonus /= 2);
        continuations.iter_mut().for_each(|bonus| *bonus /= 2);
        self.forget_search();
    }

    pub fn clear(&mut self) {
        let (history, continuations) = self.tables();
        history.fill(0);
        continuations.fill(0);
        self.corrections.clear();
        self.forget_search();
    }

    /// The history and the continuation history, flattened
    fn tables(&mut self) -> (&mut [i32], &mut [i16]) {
        let history = self.history.as_flattened_mut().as_flattened_mut();
        let continuations = self.continuations.as_flattened_mut().as_flattened_mut();
        (history, continuations.as_flattened_mut())
    }

    /// What only holds during a search: the killers, the line and the journal
    fn forget_search(&mut self) {
        self.killers = [[None; 2]; Score::MAX_PLY as usize];
        self.line = [None; Score::MAX_PLY as usize + 2];
        self.journal.clear();
        self.waiting = 0;
    }

    /// Keeps `write` for the nodes waiting to key their quiet moves, if any
    fn record(&mut self, write: Write) {
        if self.waiting > 0 {
            self.journal.push(write);
        }
    }

    /// A node starts waiting to key its quiet moves: the journal position it will take
    /// the tables back to
    pub(super) fn start_waiting(&mut self) -> usize {
        self.waiting += 1;
        self.journal.len()
    }

    pub(super) fn stop_waiting(&mut self) {
        self.waiting -= 1;
        if self.waiting == 0 {
            self.journal.clear();
        }
    }

    /// Swaps the value in the tables of each write from `start` with the one its journal
    /// entry holds: in reverse, it takes the tables back to how they were at `start`, and
    /// then forward, to how they are now
    pub(super) fn swap_journal(&mut self, start: usize, rewind: bool) {
        let Self {
            history,
            continuations,
            journal,
            ..
        } = self;
        let mut swap = |write: &mut Write| match write {
            Write::History {
                color,
                from,
                to,
                old,
            } => std::mem::swap(&mut history[*color][*from][*to], old),
            Write::Continuation {
                before,
                sq,
                piece,
                to,
                old,
            } => std::mem::swap(&mut continuations[*before][*sq][*piece][*to], old),
        };
        let entries = &mut journal[start..];
        if rewind {
            entries.iter_mut().rev().for_each(&mut swap);
        } else {
            entries.iter_mut().for_each(&mut swap);
        }
    }

    /// `mv`, made on `parent`, leads to the node at `ply` (`None` passes)
    pub(super) fn enter(&mut self, ply: u32, parent: &Board, mv: Option<Move>) {
        self.line[ply as usize] =
            mv.map(|mv| (parent.piece_at(mv.from()).expect("a piece moves"), mv.to()));
    }

    /// The moves that came one and two plies before the node at `ply`
    fn before(&self, ply: u32) -> [Option<(Piece, Square)>; 2] {
        let ply = ply as usize;
        [
            self.line[ply],
            ply.checked_sub(1).and_then(|ply| self.line[ply]),
        ]
    }

    pub(super) fn on_beta_cutoff(&mut self, node: NodeInfo, mv: Move, quiets_tried: &[Move]) {
        if !mv.is_quiet() {
            return;
        }
        let old = self.killers[node.ply as usize][0].replace(mv);
        if old != Some(mv) {
            self.killers[node.ply as usize][1] = old;
        }

        let bonus = (300 * node.depth as i32 - 250).min(Self::MAX_BONUS);

        self.update_history(node.board.side_to_move(), mv, bonus);
        self.update_continuations(node, mv, bonus);

        for &mv in quiets_tried {
            self.update_history(node.board.side_to_move(), mv, -bonus);
            self.update_continuations(node, mv, -bonus);
        }
    }

    fn update_continuations(&mut self, node: NodeInfo, mv: Move, bonus: i32) {
        let piece = node.board.piece_at(mv.from()).expect("a piece moves");
        for (before, sq) in self.before(node.ply).into_iter().flatten() {
            let old = self.continuations[before][sq][piece][mv.to()];
            self.record(Write::Continuation {
                before,
                sq,
                piece,
                to: mv.to(),
                old,
            });
            let h = i32::from(old);
            self.continuations[before][sq][piece][mv.to()] =
                (h + bonus - h * bonus.abs() / Self::MAX_BONUS) as i16;
        }
    }

    /// The tables of the moves that came one and two plies before the node at `ply`
    pub(super) fn continuations_at(&self, ply: u32) -> [Option<&Continuation>; 2] {
        self.before(ply)
            .map(|before| before.map(|(piece, sq)| &self.continuations[piece][sq]))
    }

    pub(super) fn is_killer(&self, mv: Move, ply: u32) -> bool {
        self.killers[ply as usize].contains(&Some(mv))
    }

    pub(super) fn history_bonus(&self, mv: Move, color: Color) -> i32 {
        self.history[color][mv.from()][mv.to()]
    }

    fn update_history(&mut self, color: Color, mv: Move, bonus: i32) {
        let h = self.history[color][mv.from()][mv.to()];
        self.record(Write::History {
            color,
            from: mv.from(),
            to: mv.to(),
            old: h,
        });
        self.history[color][mv.from()][mv.to()] += bonus - h * bonus.abs() / Self::MAX_BONUS;
    }

    /// Killers first, then by history and by `continuations`, of the node
    pub(super) fn quiet_key(
        &self,
        board: &Board,
        ply: u32,
        continuations: [Option<&Continuation>; 2],
        mv: Move,
    ) -> i32 {
        if let Some(idx) = self.killers[ply as usize]
            .iter()
            .position(|&killer| killer == Some(mv))
        {
            return Self::KILLER_BASE + (1 - idx as i32);
        }
        self.quiet_history(board, continuations, mv)
    }

    /// History plus what `continuations` say of `mv`
    fn quiet_history(
        &self,
        board: &Board,
        continuations: [Option<&Continuation>; 2],
        mv: Move,
    ) -> i32 {
        let piece = board.piece_at(mv.from()).expect("a piece moves");
        let continuation: i32 = continuations
            .into_iter()
            .flatten()
            .map(|table| i32::from(table[piece][mv.to()]))
            .sum();
        self.history_bonus(mv, board.side_to_move()) + continuation
    }

    /// History and continuation history of the quiet `mv` at `node`
    pub(super) fn quiet_history_at(&self, node: NodeInfo, mv: Move) -> i32 {
        self.quiet_history(node.board, self.continuations_at(node.ply), mv)
    }

    /// Captures and promotions by the material they win, then by the cheaper piece
    /// moving: a promotion wins the new piece, less the pawn
    pub(super) fn noisy_key(board: &Board, mv: Move) -> i32 {
        let attacker = board
            .piece_at(mv.from())
            .map_or(0, |p| p.kind().index() as i32);

        let mut gain = 0;
        if mv.is_capture() {
            // en passant takes a pawn that isn't on the target square
            let victim = board
                .piece_at(mv.to())
                .map_or(PieceKind::Pawn, |p| p.kind());
            gain += Self::VALUES[victim];
        }

        let base = match mv.kind() {
            MoveKind::Promotion(piece) | MoveKind::PromotionCapture(piece) => {
                gain += Self::VALUES[piece.to_piece_kind()] - Self::VALUES[PieceKind::Pawn];
                match piece {
                    PromotionPiece::Rook | PromotionPiece::Bishop => Self::UNDERPROMOTION_BASE,
                    PromotionPiece::Queen | PromotionPiece::Knight => Self::NOISY_BASE,
                }
            }
            _ => Self::NOISY_BASE,
        };

        // the 8 keeps any difference in gain above the attacker's 0 to 5
        base + 8 * gain + (5 - attacker)
    }
}

impl Default for MoveOrdering {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        search::picker::{
            MoveBuffers, NodePicker,
            tests::{
                assert_noisy_first, cut, fresh_quiets, index_of, ordered, ordered_with, picked,
                quiets,
            },
        },
        test_utils::{KIWIPETE, board, find_move},
    };

    // killers

    #[test]
    fn a_killer_is_the_first_quiet_move_of_its_ply() {
        // the last one, so it can only get to the front by being a killer
        let killer = fresh_quiets(KIWIPETE).pop().unwrap();
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &killer, 3, 1, &[]);

        let moves = ordered_with(&ordering, KIWIPETE, 3, None);
        assert_noisy_first(&board(KIWIPETE), &moves);
        assert_eq!(quiets(&moves)[0], killer, "{moves:?}");
    }

    #[test]
    fn the_tt_move_comes_before_the_killers() {
        let mut fresh = fresh_quiets(KIWIPETE);
        let (killer, tt) = (fresh.pop().unwrap(), fresh.pop().unwrap());
        let tt_move = find_move(&board(KIWIPETE), &tt);
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &killer, 3, 1, &[]);

        let moves = ordered_with(&ordering, KIWIPETE, 3, Some(tt_move));
        assert_eq!(moves[0], tt_move, "{moves:?}");
        assert_noisy_first(&board(KIWIPETE), &moves[1..]);
        assert_eq!(quiets(&moves[1..])[0], killer, "{moves:?}");
    }

    #[test]
    fn killers_belong_to_their_ply() {
        // `strong` cut deeper, so only being a killer puts `killer` before it
        let mut fresh = fresh_quiets(KIWIPETE);
        let (killer, strong) = (fresh.pop().unwrap(), fresh.pop().unwrap());
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &killer, 3, 1, &[]);
        cut(&mut ordering, KIWIPETE, &strong, 9, 10, &[]);

        let at_3 = quiets(&ordered_with(&ordering, KIWIPETE, 3, None));
        assert_eq!(at_3[..2], [killer.as_str(), strong.as_str()], "{at_3:?}");

        let at_4 = quiets(&ordered_with(&ordering, KIWIPETE, 4, None));
        assert_eq!(at_4[..2], [strong.as_str(), killer.as_str()], "{at_4:?}");
    }

    #[test]
    fn each_ply_keeps_the_two_newest_killers() {
        // `strong` cut deeper than the others, so it beats any of them that isn't a killer
        let mut fresh = fresh_quiets(KIWIPETE);
        let strong = fresh.pop().unwrap();
        let (a, b, c) = (
            fresh.pop().unwrap(),
            fresh.pop().unwrap(),
            fresh.pop().unwrap(),
        );
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &strong, 9, 10, &[]);
        for mv in [&a, &b, &c] {
            cut(&mut ordering, KIWIPETE, mv, 2, 1, &[]);
        }

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, 2, None));
        assert_eq!(
            moves[..4],
            [c.as_str(), b.as_str(), strong.as_str(), a.as_str()],
            "{moves:?}"
        );
    }

    #[test]
    fn a_repeated_killer_does_not_push_out_the_other() {
        let mut fresh = fresh_quiets(KIWIPETE);
        let strong = fresh.pop().unwrap();
        let (a, b) = (fresh.pop().unwrap(), fresh.pop().unwrap());
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &strong, 9, 10, &[]);
        for mv in [&a, &b, &b] {
            cut(&mut ordering, KIWIPETE, mv, 2, 1, &[]);
        }

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, 2, None));
        assert_eq!(
            moves[..3],
            [b.as_str(), a.as_str(), strong.as_str()],
            "{moves:?}"
        );
    }

    #[test]
    fn killers_reach_the_deepest_ply() {
        // the search orders moves up to MAX_PLY - 1, and evaluates beyond it
        let ply = Score::MAX_PLY - 1;
        let killer = fresh_quiets(KIWIPETE).pop().unwrap();
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &killer, ply, 1, &[]);

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, ply, None));
        assert_eq!(moves[0], killer, "{moves:?}");
    }

    #[test]
    fn captures_and_promotions_teach_nothing() {
        // they get ordered by what they take and what they become
        let promotion = "4k3/1P6/8/8/8/8/8/4K3 w - - 0 1";
        for (fen, noisy) in [(KIWIPETE, "e5f7"), (promotion, "b7b8n")] {
            let mut ordering = MoveOrdering::new();
            let before = ordered_with(&ordering, fen, 3, None);
            cut(&mut ordering, fen, noisy, 3, 10, &[]);

            for ply in [0, 3] {
                assert_eq!(
                    ordered_with(&ordering, fen, ply, None),
                    before,
                    "{fen} {noisy}"
                );
            }
        }
    }

    #[test]
    fn a_noisy_cutoff_keeps_the_killers() {
        // `strong` cut deeper, so `killer` only stays ahead of it while it is a killer
        let mut fresh = fresh_quiets(KIWIPETE);
        let (killer, strong) = (fresh.pop().unwrap(), fresh.pop().unwrap());
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &strong, 9, 10, &[]);
        cut(&mut ordering, KIWIPETE, &killer, 3, 1, &[]);
        for noisy in ["e5f7", "e5d7"] {
            cut(&mut ordering, KIWIPETE, noisy, 3, 1, &[]);
        }

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, 3, None));
        assert_eq!(moves[..2], [killer.as_str(), strong.as_str()], "{moves:?}");
    }

    // history

    #[test]
    fn history_brings_a_cutting_quiet_move_forward_at_every_ply() {
        let late = fresh_quiets(KIWIPETE).pop().unwrap();
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &late, 9, 4, &[]);

        // plies where it isn't a killer
        for ply in [0, 1, 8, 10] {
            let moves = ordered_with(&ordering, KIWIPETE, ply, None);
            assert_noisy_first(&board(KIWIPETE), &moves);
            assert_eq!(quiets(&moves)[0], late, "ply {ply}: {moves:?}");
        }
    }

    #[test]
    fn deeper_cutoffs_weigh_more() {
        // `shallow` comes first in a fresh order, so equal bonuses would keep it ahead
        let fresh = fresh_quiets(KIWIPETE);
        let (shallow, deep) = (&fresh[0], &fresh[1]);
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, shallow, 9, 2, &[]);
        cut(&mut ordering, KIWIPETE, deep, 9, 8, &[]);

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, 0, None));
        assert!(
            index_of(&moves, deep) < index_of(&moves, shallow),
            "{moves:?}"
        );
    }

    #[test]
    fn quiets_tried_before_a_cutoff_go_last() {
        let fresh = fresh_quiets(KIWIPETE);
        let (tried, cutter) = (&fresh[0], fresh.last().unwrap());
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, cutter, 9, 4, &[tried.as_str()]);

        let moves = quiets(&ordered_with(&ordering, KIWIPETE, 0, None));
        assert_eq!(moves.first(), Some(cutter), "{moves:?}");
        assert_eq!(moves.last(), Some(tried), "{moves:?}");
    }

    #[test]
    fn history_stays_below_captures_and_killers() {
        // no amount of cutoffs takes a move out of the quiet band, either way
        let mut fresh = fresh_quiets(KIWIPETE);
        let (killer, pushed) = (fresh.pop().unwrap(), fresh.pop().unwrap());
        let pulled = fresh.remove(0);
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, KIWIPETE, &killer, 3, 1, &[]);

        let kiwipete = board(KIWIPETE);
        let (pushed_move, pulled_move) =
            (find_move(&kiwipete, &pushed), find_move(&kiwipete, &pulled));
        for _ in 0..100_000 {
            ordering.on_beta_cutoff(
                NodeInfo::full_window(&kiwipete, 9, 20),
                pushed_move,
                &[pulled_move],
            );
        }

        let at_0 = ordered_with(&ordering, KIWIPETE, 0, None);
        assert_noisy_first(&kiwipete, &at_0);
        let quiets_at_0 = quiets(&at_0);
        assert_eq!(quiets_at_0.first(), Some(&pushed), "{quiets_at_0:?}");
        assert_eq!(quiets_at_0.last(), Some(&pulled), "{quiets_at_0:?}");

        let at_3 = ordered_with(&ordering, KIWIPETE, 3, None);
        assert_noisy_first(&kiwipete, &at_3);
        assert_eq!(
            quiets(&at_3)[..2],
            [killer.as_str(), pushed.as_str()],
            "{at_3:?}"
        );
    }

    #[test]
    fn history_is_kept_apart_for_each_color() {
        // the same pieces on the same squares, so every move exists for both colors
        let white = "4k3/8/8/8/8/8/8/R3K3 w - - 0 1";
        let black = "4K3/8/8/8/8/8/8/r3k3 b - - 0 1";
        let before = ordered(black);
        let late = quiets(&before).pop().unwrap();
        let mut ordering = MoveOrdering::new();
        cut(&mut ordering, white, &late, 9, 10, &[]);

        assert_eq!(quiets(&ordered_with(&ordering, white, 0, None))[0], late);
        assert_eq!(ordered_with(&ordering, black, 0, None), before);
    }

    #[test]
    fn deferred_quiets_get_the_keys_of_the_node_start() {
        let position = board(KIWIPETE);
        let mut ordering = MoveOrdering::new();
        let fresh = quiets(&ordered(KIWIPETE));
        cut(&mut ordering, KIWIPETE, &fresh[fresh.len() - 1], 3, 9, &[]);
        let at_start = picked(&ordering, &position, 2, None);

        let mut picker =
            NodePicker::deferred(&position, None, &mut ordering, 2, MoveBuffers::default());
        let mut moves = vec![picker.next(&position, &mut ordering).unwrap()];
        assert!(!moves[0].is_quiet());
        // what the search of the first move teaches, at the plies below
        let pushed = &fresh[fresh.len() / 2];
        let tried: Vec<&str> = fresh[..3].iter().map(String::as_str).collect();
        for _ in 0..1000 {
            cut(&mut ordering, KIWIPETE, pushed, 3, 9, &tried);
        }
        let after = picked(&ordering, &position, 2, None);
        assert_ne!(quiets(&after), quiets(&at_start));

        while let Some(mv) = picker.next(&position, &mut ordering) {
            moves.push(mv);
        }
        picker.finish(&mut ordering);
        assert_eq!(moves, at_start);
        // and the tables are back to what the cuts left
        assert_eq!(picked(&ordering, &position, 2, None), after);
        assert!(ordering.journal.is_empty());
    }
}
