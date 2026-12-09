use crate::{
    board::Board,
    chess_move::{Move, MoveKind, PromotionPiece},
    search::MoveOrdering,
};

/// A move with its key, so that sorting puts the highest keys first, and among equal
/// ones the move that came first
fn pack(key: i32, idx: usize, mv: Move) -> u64 {
    // i32 -> u32 keeping the order, inverted for the highest first
    let inverted = !((key as u32) ^ 0x8000_0000);
    (u64::from(inverted) << 32) | ((idx as u64) << 16) | u64::from(mv.raw())
}

/// `moves` packed with their keys by [`pack`] into `packed`
fn pack_into(moves: &[Move], packed: &mut Vec<u64>, key: impl Fn(Move) -> i32) {
    let indexed = moves.iter().enumerate();
    packed.extend(indexed.map(|(i, &mv)| pack(key(mv), i, mv)));
}

fn unpack(packed: u64) -> Move {
    Move::from_raw(packed as u16) // the low 16 bits are the move
}

fn is_underpromotion(mv: Move) -> bool {
    matches!(
        mv.kind(),
        MoveKind::Promotion(PromotionPiece::Rook | PromotionPiece::Bishop)
            | MoveKind::PromotionCapture(PromotionPiece::Rook | PromotionPiece::Bishop)
    )
}

/// The moves of a node, sorted a stage at a time, since the first ones often cut: the
/// move of the table, the noisy moves that don't lose material, the quiet ones, the
/// captures that do, and the rook and bishop promotions. A capture's exchange only gets
/// evaluated when its turn comes. The quiet moves get their keys as the node starts:
/// with the history that the moves before them leave, the tree grew a third. The moves
/// aren't checked for legality. `Q` is how the quiet ones may wait for their turn
pub(super) struct Picker<Q> {
    stage: Stage,
    /// Whether the captures that lose material come after the quiet moves, or never
    keep_losing: bool,
    /// Only if it's one of the moves here
    tt_move: Option<Move>,
    /// Packed with their keys by [`pack`]
    noisy: Vec<u64>,
    next_noisy: usize,
    quiets: Vec<u64>,
    next_quiet: usize,
    /// In the order they came
    losing_captures: Vec<Move>,
    next_losing: usize,
    /// Where the moves get generated, before getting their keys
    generated: Vec<Move>,
    /// What generates the noisy moves when their turn comes
    generate_noisy: fn(&Board, &mut Vec<Move>),
    /// The quiet moves, until they get their keys
    deferred: Option<Q>,
}

/// The picker of the root and of quiescence
pub(super) type MovePicker = Picker<Never>;

/// The picker of `negamax`, which takes the ordering at each move, for the quiet moves of
/// [`NodePicker::deferred`] to get their keys when their turn comes
pub(super) type NodePicker = Picker<Deferred>;

/// How the quiet moves of a [`Picker`] wait for their turn
pub(super) trait Waiting: Sized {
    /// What the picker takes at each move, to give them their keys
    type Lent<'a>;

    /// Generates the quiet moves of `picker`, with their keys
    fn key_quiets(self, picker: &mut Picker<Self>, board: &Board, lent: &mut Self::Lent<'_>);
}

/// They don't: the picker has them from its start
pub(super) enum Never {}

impl Waiting for Never {
    type Lent<'a> = ();

    fn key_quiets(self, _: &mut Picker<Self>, _: &Board, (): &mut ()) {
        match self {}
    }
}

/// They get the keys of the ordering as the node started
pub(super) struct Deferred {
    /// The journal position of the [`MoveOrdering`] then
    start: usize,
    ply: u32,
}

impl Waiting for Deferred {
    type Lent<'a> = &'a mut MoveOrdering;

    fn key_quiets(
        self,
        picker: &mut Picker<Self>,
        board: &Board,
        ordering: &mut &mut MoveOrdering,
    ) {
        let Deferred { start, ply } = self;
        picker.generated.clear();
        board.generate_quiets_into(&mut picker.generated);
        ordering.swap_journal(start, true);
        let continuations = ordering.continuations_at(ply);
        pack_into(&picker.generated, &mut picker.quiets, |mv| {
            ordering.quiet_key(board, ply, continuations, mv)
        });
        ordering.swap_journal(start, false);
        ordering.stop_waiting();
    }
}

/// The lists of a [`Picker`], which the search hands from one node to the next of the
/// same ply, so that their memory only gets allocated once
#[derive(Default)]
pub(super) struct MoveBuffers {
    noisy: Vec<u64>,
    quiets: Vec<u64>,
    losing_captures: Vec<Move>,
    generated: Vec<Move>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    TtMove,
    SortNoisy,
    GoodNoisy,
    SortQuiets,
    Quiets,
    LosingCaptures,
    Underpromotions,
    Done,
}

impl<Q: Waiting> Picker<Q> {
    /// The move from the table, if the generators would give it here, is tried before
    /// any other gets generated
    pub(super) fn new(
        board: &Board,
        tt_move: Option<Move>,
        ordering: &MoveOrdering,
        ply: u32,
        buffers: MoveBuffers,
    ) -> Self {
        let mut picker = Self::start(board, tt_move, Board::generate_noisy_into, true, buffers);
        board.generate_quiets_into(&mut picker.generated);
        let continuations = ordering.continuations_at(ply);
        pack_into(&picker.generated, &mut picker.quiets, |mv| {
            ordering.quiet_key(board, ply, continuations, mv)
        });
        picker
    }

    /// No move generated yet, the one from the table only if the generators would give it
    fn start(
        board: &Board,
        tt_move: Option<Move>,
        generate_noisy: fn(&Board, &mut Vec<Move>),
        keep_losing: bool,
        buffers: MoveBuffers,
    ) -> Self {
        let MoveBuffers {
            mut noisy,
            mut quiets,
            mut losing_captures,
            mut generated,
        } = buffers;
        noisy.clear();
        quiets.clear();
        losing_captures.clear();
        generated.clear();

        Self {
            stage: Stage::TtMove,
            keep_losing,
            tt_move: tt_move.filter(|&mv| board.is_pseudo_legal(mv)),
            noisy,
            next_noisy: 0,
            quiets,
            next_quiet: 0,
            losing_captures,
            next_losing: 0,
            generated,
            generate_noisy,
            deferred: None,
        }
    }

    fn into_buffers(self) -> MoveBuffers {
        MoveBuffers {
            noisy: self.noisy,
            quiets: self.quiets,
            losing_captures: self.losing_captures,
            generated: self.generated,
        }
    }

    fn pick(&mut self, board: &Board, lent: &mut Q::Lent<'_>) -> Option<Move> {
        let tt_move = self.tt_move;
        loop {
            match self.stage {
                Stage::TtMove => {
                    self.stage = Stage::SortNoisy;
                    if tt_move.is_some() {
                        return tt_move;
                    }
                }
                Stage::SortNoisy => {
                    self.generated.clear();
                    (self.generate_noisy)(board, &mut self.generated);
                    pack_into(&self.generated, &mut self.noisy, |mv| {
                        MoveOrdering::noisy_key(board, mv)
                    });
                    self.noisy.sort_unstable();
                    self.stage = Stage::GoodNoisy;
                }
                Stage::GoodNoisy => {
                    // the underpromotions, sorted last, wait for their own stage
                    while let Some(&packed) = self.noisy.get(self.next_noisy)
                        && !is_underpromotion(unpack(packed))
                    {
                        self.next_noisy += 1;
                        let mv = unpack(packed);
                        if Some(mv) == tt_move {
                            continue;
                        }
                        if !mv.is_promotion() && !board.see(mv, 0) {
                            if self.keep_losing {
                                self.losing_captures.push(mv);
                            }
                            continue;
                        }
                        return Some(mv);
                    }
                    self.stage = Stage::SortQuiets;
                }
                Stage::SortQuiets => {
                    if let Some(deferred) = self.deferred.take() {
                        deferred.key_quiets(self, board, lent);
                    }
                    self.quiets.sort_unstable();
                    self.stage = Stage::Quiets;
                }
                Stage::Quiets => {
                    while let Some(&packed) = self.quiets.get(self.next_quiet) {
                        self.next_quiet += 1;
                        if Some(unpack(packed)) != tt_move {
                            return Some(unpack(packed));
                        }
                    }
                    self.stage = Stage::LosingCaptures;
                }
                Stage::LosingCaptures => {
                    if let Some(&mv) = self.losing_captures.get(self.next_losing) {
                        self.next_losing += 1;
                        return Some(mv);
                    }
                    self.stage = Stage::Underpromotions;
                }
                Stage::Underpromotions => {
                    while let Some(&packed) = self.noisy.get(self.next_noisy) {
                        self.next_noisy += 1;
                        if Some(unpack(packed)) != tt_move {
                            return Some(unpack(packed));
                        }
                    }
                    self.stage = Stage::Done;
                }
                Stage::Done => return None,
            }
        }
    }
}

impl MovePicker {
    /// Only the captures that don't lose material in the exchange, for quiescence: the
    /// others won't improve on standing pat. The table's move goes first if it's one of
    /// the captures, whatever it loses: a search already found it the best there
    pub(super) fn new_captures(board: &Board, tt_move: Option<Move>, buffers: MoveBuffers) -> Self {
        // only a capture: the table's move may be quiet, from negamax
        let tt_move = tt_move.filter(|mv| mv.is_capture());
        Self::start(
            board,
            tt_move,
            Board::generate_captures_into,
            false,
            buffers,
        )
    }

    pub(super) fn next(&mut self, board: &Board) -> Option<Move> {
        self.pick(board, &mut ())
    }

    pub(super) fn into_iterator<'board>(self, board: &'board Board) -> MovePickerIterator<'board> {
        MovePickerIterator {
            move_picker: self,
            board,
        }
    }
}

impl NodePicker {
    /// The same order as [`Picker::new`], but the quiet moves only get generated and
    /// keyed when their turn comes, since the moves before them often cut. They get the
    /// keys they would have as the node starts: the ordering takes back what the
    /// searches of the moves before them wrote
    pub(super) fn deferred(
        board: &Board,
        tt_move: Option<Move>,
        ordering: &mut MoveOrdering,
        ply: u32,
        buffers: MoveBuffers,
    ) -> Self {
        let mut picker = Self::start(board, tt_move, Board::generate_noisy_into, true, buffers);
        picker.deferred = Some(Deferred {
            start: ordering.start_waiting(),
            ply,
        });
        picker
    }

    pub(super) fn next(&mut self, board: &Board, mut ordering: &mut MoveOrdering) -> Option<Move> {
        self.pick(board, &mut ordering)
    }

    /// The lists back, for the next node of the same ply
    pub(super) fn finish(self, ordering: &mut MoveOrdering) -> MoveBuffers {
        if self.deferred.is_some() {
            ordering.stop_waiting();
        }
        self.into_buffers()
    }
}

pub(super) struct MovePickerIterator<'board> {
    move_picker: MovePicker,
    board: &'board Board,
}

impl MovePickerIterator<'_> {
    /// The lists back, for the next node of the same ply
    pub(super) fn into_buffers(self) -> MoveBuffers {
        self.move_picker.into_buffers()
    }
}

impl Iterator for MovePickerIterator<'_> {
    type Item = Move;

    fn next(&mut self) -> Option<Self::Item> {
        self.move_picker.next(self.board)
    }
}

#[cfg(test)]
pub(super) mod tests {
    use std::{cmp::Reverse, io};

    use super::*;
    use crate::{
        search::{Budget, NodeInfo, Searcher, TranspositionTable},
        test_utils::{
            KIWIPETE, PERFT_POSITIONS, board, both_colors, find_move, legal_uci, moves_of, sorted,
        },
    };

    /// The legal moves of `fen` in the order the search tries them at `ply`, with `first`
    /// (the move from the TT) put before the others.
    pub(in crate::search) fn ordered_with(
        ordering: &MoveOrdering,
        fen: &str,
        ply: u32,
        first: Option<Move>,
    ) -> Vec<Move> {
        let position = board(fen);
        legal(&position, picked(ordering, &position, ply, first))
    }

    /// The ones of `moves` that are legal in `board`
    fn legal(board: &Board, moves: Vec<Move>) -> Vec<Move> {
        let in_check = board.is_in_check(board.side_to_move());
        moves
            .into_iter()
            .filter(|&mv| board.is_legal(mv, in_check))
            .collect()
    }

    /// The order before the search taught anything to the ordering.
    pub(in crate::search) fn ordered(fen: &str) -> Vec<Move> {
        ordered_after(fen, None)
    }

    /// The same, with `first` put before the others.
    fn ordered_after(fen: &str, first: Option<Move>) -> Vec<Move> {
        ordered_with(&MoveOrdering::new(), fen, 0, first)
    }

    fn ordered_uci(fen: &str) -> Vec<String> {
        ordered(fen).into_iter().map(Move::to_uci).collect()
    }

    pub(in crate::search) fn index_of(moves: &[String], uci: &str) -> usize {
        moves
            .iter()
            .position(|mv| mv == uci)
            .unwrap_or_else(|| panic!("{uci} not in {moves:?}"))
    }

    /// The quiet moves of `moves`, in the order they come.
    pub(in crate::search) fn quiets(moves: &[Move]) -> Vec<String> {
        moves
            .iter()
            .filter(|mv| mv.is_quiet())
            .map(|mv| mv.to_uci())
            .collect()
    }

    /// The quiet moves of `fen` before the search taught anything to the ordering.
    pub(in crate::search) fn fresh_quiets(fen: &str) -> Vec<String> {
        quiets(&ordered(fen))
    }

    /// `uci` caused a beta cutoff in `fen`, after the quiet moves `tried` failed to.
    pub(in crate::search) fn cut(
        ordering: &mut MoveOrdering,
        fen: &str,
        uci: &str,
        ply: u32,
        depth: u32,
        tried: &[&str],
    ) {
        let position = board(fen);
        let tried: Vec<Move> = tried.iter().map(|t| find_move(&position, t)).collect();
        ordering.on_beta_cutoff(
            NodeInfo::full_window(&position, depth, ply),
            find_move(&position, uci),
            &tried,
        );
    }

    /// Captures and promotions come first, then the quiet moves, the captures that lose
    /// material, and the rook and bishop promotions.
    fn band(board: &Board, mv: Move) -> u8 {
        match mv {
            _ if is_underpromotion(mv) => 3,
            _ if mv.is_quiet() => 1,
            _ if !mv.is_promotion() && !board.see(mv, 0) => 2,
            _ => 0,
        }
    }

    pub(in crate::search) fn assert_noisy_first(board: &Board, moves: &[Move]) {
        let bands = moves.iter().map(|&mv| band(board, mv));
        assert!(bands.is_sorted(), "{moves:?}");
    }

    // the picker

    /// Every move `MovePicker` gives, with `ordering` the same throughout
    pub(in crate::search) fn picked(
        ordering: &MoveOrdering,
        board: &Board,
        ply: u32,
        tt_move: Option<Move>,
    ) -> Vec<Move> {
        let moves = MovePicker::new(board, tt_move, ordering, ply, MoveBuffers::default());
        moves.into_iterator(board).collect()
    }

    /// The moves of `board` in the order the picker should give them, sorted all at once:
    /// the TT move, then each band by its keys
    fn fully_sorted(
        ordering: &MoveOrdering,
        board: &Board,
        ply: u32,
        tt_move: Option<Move>,
    ) -> Vec<Move> {
        let key = |mv: Move| match mv.is_quiet() {
            true => ordering.quiet_key(board, ply, ordering.continuations_at(ply), mv),
            false => MoveOrdering::noisy_key(board, mv),
        };
        let mut moves = board.generate_noisy();
        moves.extend(board.generate_quiets());
        // stable, so equal keys keep the order they were generated in
        moves.sort_by_key(|&mv| (Some(mv) != tt_move, band(board, mv), Reverse(key(mv))));
        moves
    }

    #[test]
    fn the_picker_gives_the_order_of_a_full_sort() {
        // the search leaves killers and history for the ordering to use
        let mut ordering = MoveOrdering::new();
        let fens: Vec<String> = PERFT_POSITIONS.into_iter().flat_map(both_colors).collect();
        for fen in &fens {
            let mut tt = TranspositionTable::new(1);
            Searcher::new(Budget::depth(Some(6)), &mut tt, &mut ordering)
                .search_root(&board(fen), &[], &mut io::sink())
                .unwrap();
        }

        // a move of another position, which the picker has to leave out
        let elsewhere = find_move(&board(KIWIPETE), "e2a6");
        for fen in &fens {
            let position = board(fen);
            let moves = position.generate_moves();
            let tt_moves = moves.into_iter().map(Some).chain([None, Some(elsewhere)]);
            for (tt_move, ply) in tt_moves.zip((0..4).cycle()) {
                assert_eq!(
                    picked(&ordering, &position, ply, tt_move),
                    fully_sorted(&ordering, &position, ply, tt_move),
                    "{fen}, {tt_move:?} from the table, at ply {ply}"
                );
            }
        }
    }

    // the order of a fresh ordering

    #[test]
    fn ordering_keeps_every_legal_move() {
        for fen in PERFT_POSITIONS {
            assert_eq!(sorted(ordered_uci(fen)), legal_uci(fen), "{fen}");
        }
    }

    #[test]
    fn the_tt_move_comes_first_and_only_once() {
        // the last move gets promoted, and the others keep their order
        for fen in PERFT_POSITIONS {
            let moves = ordered(fen);
            let last = *moves.last().unwrap();
            let after = ordered_after(fen, Some(last));

            assert_eq!(after[0], last, "{fen}");
            assert_eq!(after[1..], moves[..moves.len() - 1], "{fen}");
        }
    }

    #[test]
    fn captures_come_before_quiet_moves() {
        for fen in PERFT_POSITIONS {
            assert_noisy_first(&board(fen), &ordered(fen));
        }
    }

    #[test]
    fn most_valuable_victim_first() {
        // Qxd7 takes a rook, exf5 only a knight, even though the pawn is the cheaper attacker
        let moves = ordered_uci("6k1/3r4/8/5n2/4P3/8/8/3Q2K1 w - - 0 1");
        assert_eq!(moves[0], "d1d7", "{moves:?}");
        assert!(
            index_of(&moves, "d1d7") < index_of(&moves, "e4f5"),
            "{moves:?}"
        );
    }

    #[test]
    fn least_valuable_attacker_first() {
        // the same knight, taken by a pawn or by the queen
        let moves = ordered_uci("6k1/8/8/5n2/4P3/7Q/8/6K1 w - - 0 1");
        assert!(
            index_of(&moves, "e4f5") < index_of(&moves, "h3f5"),
            "{moves:?}"
        );
    }

    #[test]
    fn a_capture_that_loses_material_comes_after_the_quiet_moves() {
        // Qxd5 exd5: the queen for a pawn
        let moves = ordered_uci("4k3/8/4p3/3p4/8/8/8/3QK3 w - - 0 1");
        assert_eq!(moves.last().map(String::as_str), Some("d1d5"), "{moves:?}");
    }

    #[test]
    fn en_passant_is_ordered_as_a_capture() {
        // the target square is empty, but the victim is a pawn
        let moves = ordered_uci("4k3/8/8/3pP3/8/8/8/4K3 w - d6 0 1");
        assert_eq!(moves[0], "e5d6", "{moves:?}");
    }

    #[test]
    fn a_promotion_counts_as_taking_the_new_piece_less_the_pawn() {
        // a queen less a pawn: less than taking a queen, more than a rook
        let moves = ordered_uci("7k/1P6/8/3r1q2/4P3/8/8/6K1 w - - 0 1");
        assert_eq!(moves[..3], ["e4f5", "b7b8q", "e4d5"], "{moves:?}");

        // a knight less a pawn: less than taking a knight, more than a pawn
        let moves = ordered_uci("7k/1P6/8/3n1p2/4P3/8/8/6K1 w - - 0 1");
        assert_eq!(moves[..4], ["b7b8q", "e4d5", "b7b8n", "e4f5"], "{moves:?}");
    }

    #[test]
    fn rook_and_bishop_promotions_come_last() {
        let moves = ordered_uci("4k3/1P6/8/8/8/8/8/4K3 w - - 0 1");
        assert_eq!(moves[..2], ["b7b8q", "b7b8n"], "{moves:?}");
        assert_eq!(moves[moves.len() - 2..], ["b7b8r", "b7b8b"], "{moves:?}");
    }

    #[test]
    fn quiescence_gets_only_the_winning_captures_in_the_same_order() {
        // axb8 promotes on a square the rook defends
        let promotions = "1n2k3/P7/1r6/8/8/8/8/4K3 w - - 0 1";
        for fen in PERFT_POSITIONS.into_iter().chain([promotions]) {
            let board = board(fen);
            let captures = MovePicker::new_captures(&board, None, MoveBuffers::default())
                .into_iterator(&board);
            let captures = legal(&board, captures.collect());
            let expected: Vec<Move> = ordered(fen)
                .into_iter()
                .filter(|&mv| mv.is_capture() && board.see(mv, 0))
                .collect();

            assert_eq!(captures, expected, "{fen}");
        }
    }

    /// The legal moves the quiescence gets from `fen`, with `tt_move` from the table
    fn captures_after(fen: &str, tt_move: Option<&str>) -> Vec<String> {
        let board = board(fen);
        let tt_move = tt_move.map(|uci| find_move(&board, uci));
        let captures = MovePicker::new_captures(&board, tt_move, MoveBuffers::default())
            .into_iterator(&board)
            .collect();
        legal(&board, captures)
            .into_iter()
            .map(Move::to_uci)
            .collect()
    }

    #[test]
    fn the_tt_move_comes_first_in_the_quiescence_and_only_once() {
        let captures = captures_after(KIWIPETE, None);
        let last = captures.last().unwrap();
        let after = captures_after(KIWIPETE, Some(last));

        assert_eq!(&after[0], last);
        assert_eq!(after[1..], captures[..captures.len() - 1]);
    }

    #[test]
    fn a_quiet_tt_move_stays_out_of_the_quiescence() {
        assert_eq!(
            captures_after(KIWIPETE, Some("a2a3")),
            captures_after(KIWIPETE, None)
        );
    }

    #[test]
    fn a_tt_move_that_loses_material_still_gets_searched() {
        // Qxd5 exd5: the queen for a pawn
        let fen = "4k3/8/4p3/3p4/8/8/8/3QK3 w - - 0 1";
        assert!(captures_after(fen, None).is_empty());
        assert_eq!(captures_after(fen, Some("d1d5")), ["d1d5"]);
    }

    #[test]
    fn deferring_keeps_the_order_whatever_the_move_from_the_table() {
        let ordering = MoveOrdering::new();
        for fen in PERFT_POSITIONS {
            let position = board(fen);
            let candidates = std::iter::once(None).chain(moves_of(&position).into_iter().map(Some));
            for tt_move in candidates {
                let mut deferred_ordering = MoveOrdering::new();
                let mut picker = NodePicker::deferred(
                    &position,
                    tt_move,
                    &mut deferred_ordering,
                    0,
                    MoveBuffers::default(),
                );
                let mut moves = Vec::new();
                while let Some(mv) = picker.next(&position, &mut deferred_ordering) {
                    moves.push(mv);
                }
                assert_eq!(
                    moves,
                    picked(&ordering, &position, 0, tt_move),
                    "{fen} {tt_move:?}"
                );
            }
        }
    }
}
