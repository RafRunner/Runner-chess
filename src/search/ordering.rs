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
    /// While a node waits to key its quiet moves ([`NodePicker::deferred`]), each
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
    fn start_waiting(&mut self) -> usize {
        self.waiting += 1;
        self.journal.len()
    }

    fn stop_waiting(&mut self) {
        self.waiting -= 1;
        if self.waiting == 0 {
            self.journal.clear();
        }
    }

    /// Swaps the value in the tables of each write from `start` with the one its journal
    /// entry holds: in reverse, it takes the tables back to how they were at `start`, and
    /// then forward, to how they are now
    fn swap_journal(&mut self, start: usize, rewind: bool) {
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
    fn continuations_at(&self, ply: u32) -> [Option<&Continuation>; 2] {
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
    fn quiet_key(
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
    fn noisy_key(board: &Board, mv: Move) -> i32 {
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
/// aren't checked for legality
pub(super) struct MovePicker {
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
    /// For [`NodePicker::deferred`], until the quiet moves get their keys
    deferred: Option<Deferred>,
}

/// The quiet moves of a node, waiting for their turn
#[derive(Clone, Copy)]
struct Deferred {
    /// The journal position of the [`MoveOrdering`] as the node started
    start: usize,
    ply: u32,
}

/// The lists of a [`MovePicker`], which the search hands from one node to the next of the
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

impl MovePicker {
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

    fn new_deferred(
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

    /// The quiet moves with the keys of the ordering as the node started
    fn key_deferred_quiets(
        &mut self,
        board: &Board,
        ordering: &mut MoveOrdering,
        deferred: Deferred,
    ) {
        let Deferred { start, ply } = deferred;
        self.generated.clear();
        board.generate_quiets_into(&mut self.generated);
        ordering.swap_journal(start, true);
        let continuations = ordering.continuations_at(ply);
        pack_into(&self.generated, &mut self.quiets, |mv| {
            ordering.quiet_key(board, ply, continuations, mv)
        });
        ordering.swap_journal(start, false);
        ordering.stop_waiting();
    }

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

    pub(super) fn next(&mut self, board: &Board) -> Option<Move> {
        self.pick(board, None)
    }

    /// With the ordering only from [`NodePicker`], the one to have deferred quiets
    fn pick(&mut self, board: &Board, mut ordering: Option<&mut MoveOrdering>) -> Option<Move> {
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
                        let ordering = ordering.take().expect("only a NodePicker defers");
                        self.key_deferred_quiets(board, ordering, deferred);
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

    pub(super) fn into_iterator<'board>(self, board: &'board Board) -> MovePickerIterator<'board> {
        MovePickerIterator {
            move_picker: self,
            board,
        }
    }
}

/// The picker of `negamax`, which takes the ordering at each move, for the quiet moves of
/// [`NodePicker::deferred`] to get their keys when their turn comes
pub(super) struct NodePicker(MovePicker);

impl NodePicker {
    pub(super) fn new(
        board: &Board,
        tt_move: Option<Move>,
        ordering: &MoveOrdering,
        ply: u32,
        buffers: MoveBuffers,
    ) -> Self {
        Self(MovePicker::new(board, tt_move, ordering, ply, buffers))
    }

    /// The same order as [`NodePicker::new`], but the quiet moves only get generated and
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
        Self(MovePicker::new_deferred(
            board, tt_move, ordering, ply, buffers,
        ))
    }

    pub(super) fn next(&mut self, board: &Board, ordering: &mut MoveOrdering) -> Option<Move> {
        self.0.pick(board, Some(ordering))
    }

    /// The lists back, for the next node of the same ply
    pub(super) fn finish(self, ordering: &mut MoveOrdering) -> MoveBuffers {
        if self.0.deferred.is_some() {
            ordering.stop_waiting();
        }
        self.0.into_buffers()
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
mod tests {
    use std::{cmp::Reverse, io};

    use super::*;
    use crate::{
        search::{Budget, Searcher, TranspositionTable},
        test_utils::{
            KIWIPETE, PERFT_POSITIONS, board, both_colors, find_move, legal_uci, moves_of, sorted,
        },
    };

    /// The legal moves of `fen` in the order the search tries them at `ply`, with `first`
    /// (the move from the TT) put before the others.
    fn ordered_with(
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
    fn ordered(fen: &str) -> Vec<Move> {
        ordered_after(fen, None)
    }

    /// The same, with `first` put before the others.
    fn ordered_after(fen: &str, first: Option<Move>) -> Vec<Move> {
        ordered_with(&MoveOrdering::new(), fen, 0, first)
    }

    fn ordered_uci(fen: &str) -> Vec<String> {
        ordered(fen).into_iter().map(Move::to_uci).collect()
    }

    fn index_of(moves: &[String], uci: &str) -> usize {
        moves
            .iter()
            .position(|mv| mv == uci)
            .unwrap_or_else(|| panic!("{uci} not in {moves:?}"))
    }

    /// The quiet moves of `moves`, in the order they come.
    fn quiets(moves: &[Move]) -> Vec<String> {
        moves
            .iter()
            .filter(|mv| mv.is_quiet())
            .map(|mv| mv.to_uci())
            .collect()
    }

    /// The quiet moves of `fen` before the search taught anything to the ordering.
    fn fresh_quiets(fen: &str) -> Vec<String> {
        quiets(&ordered(fen))
    }

    /// `uci` caused a beta cutoff in `fen`, after the quiet moves `tried` failed to.
    fn cut(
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

    fn assert_noisy_first(board: &Board, moves: &[Move]) {
        let bands = moves.iter().map(|&mv| band(board, mv));
        assert!(bands.is_sorted(), "{moves:?}");
    }

    // the picker

    /// Every move `MovePicker` gives, with `ordering` the same throughout
    fn picked(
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
