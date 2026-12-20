mod correction;
mod draw;
mod futility;
mod limits;
mod lmr;
mod node;
mod null;
mod ordering;
mod picker;
mod root;
mod tt;

pub use limits::{Budget, Limits, Ponder};
pub use ordering::MoveOrdering;
pub use tt::TranspositionTable;

use std::{
    mem,
    sync::atomic::{AtomicBool, Ordering},
    time::Instant,
};

use node::{NodeInfo, Outcome};
use picker::{MoveBuffers, MovePicker, NodePicker};
use tt::{Bound, Entry};

use crate::{
    board::Board,
    chess_move::Move,
    eval::{self, AccumulatorStack, Accumulators, EvalNoise},
    rng::Rng,
    score::Score,
    zobrist::ZobristHash,
};

/// Nodes without a move from the table get a ply less from this depth on
const IIR_MIN_DEPTH: u32 = 4;
/// Up to this depth the quiet moves wait for their turn to be generated and keyed (see
/// [`NodePicker::deferred`]). Deeper, the writes the node would have to take back
/// grow with its tree
const DEFER_QUIETS_MAX_DEPTH: u32 = 8;

/// A search of one position, from `go` to `bestmove`. `'search` is how long it can use
/// what it borrows from the engine: the table and the `stop` flag.
pub struct Searcher<'search> {
    budget: Budget,
    nodes: u64,
    seldepth: u32,
    completed_depth: u32,
    /// The score of the last iteration that finished
    completed_score: Option<Score>,
    /// The best move of the last iteration that finished, which a variety may not play
    completed_best: Option<Move>,
    /// The positions of the game before the root, then the line being searched
    hashes: Vec<ZobristHash>,
    /// The network's hidden layer along the line being searched, the current node's last
    accumulators: AccumulatorStack,
    /// The static eval of each node along the line being searched, by ply: `None` in check
    static_evals: Vec<Option<Score>>,
    /// The lists of moves of each ply, kept from node to node so they don't get allocated
    /// for every one
    move_buffers: Vec<MoveBuffers>,
    quiets_tried: Vec<Vec<Move>>,
    /// The move each ply leaves out, while it checks whether the table's move is singular
    excluded: Vec<Option<Move>>,
    /// How many moves of the line down to each ply got two plies more for being singular
    doubles: Vec<u8>,
    /// The move about to be entered is one of those
    doubling: bool,
    tt: &'search mut TranspositionTable,
    ordering: &'search mut MoveOrdering,
    /// The index of the hash of the root position on the hashes vec
    root_index: usize,
    /// the ply that passed, in the line being searched
    null_ply: Option<u32>,
    /// The search ran out of budget or got stopped, and is on its way back to the root
    stopped: bool,
    /// Set from another thread when the GUI sends `stop`
    stop: Option<&'search AtomicBool>,
    /// The clock of a search on the opponent's time
    ponder: Option<&'search Ponder>,
    /// Added to every static evaluation
    noise: Option<EvalNoise>,
    /// Plays one of the moves close to the best instead of it
    variety: Option<Variety>,
}

/// The `Variety` option: instead of the best move, one of those within `margin`
/// centipawns of it, drawn with `rng`
#[derive(Debug, Clone)]
pub struct Variety {
    pub margin: i16,
    pub rng: Rng,
}

/// Singular extensions only at this depth or more, with an entry at most
/// SINGULAR_DEPTH_MARGIN plies shallower, and the other moves have to stay
/// SINGULAR_MARGIN 64ths of a centipawn a ply of depth below its score
const SINGULAR_MIN_DEPTH: u32 = 8;
const SINGULAR_DEPTH_MARGIN: u32 = 3;
const SINGULAR_MARGIN: i32 = 64;
/// Two plies more when the other moves stay this many centipawns further below, off
/// the principal variation and at most SINGULAR_MAX_DOUBLES times in a line
const SINGULAR_DOUBLE_MARGIN: i16 = 20;
const SINGULAR_MAX_DOUBLES: u8 = 6;

#[derive(Debug, PartialEq, Eq)]
enum Singular {
    No,
    /// By one ply, or by two when the other moves are far below
    Extend(i32),
    /// Not singular, and the node is expected to fail high with it anyway
    Reduce,
    Cut(Score),
}

impl<'search> Searcher<'search> {
    pub fn new(
        budget: Budget,
        tt: &'search mut TranspositionTable,
        ordering: &'search mut MoveOrdering,
    ) -> Self {
        Self {
            budget,
            nodes: 0,
            seldepth: 0,
            completed_depth: 0,
            completed_score: None,
            completed_best: None,
            hashes: Vec::with_capacity(100 + Score::MAX_PLY as usize),
            accumulators: AccumulatorStack::new(Score::MAX_PLY as usize),
            static_evals: vec![None; Score::MAX_PLY as usize + 1],
            move_buffers: (0..=Score::MAX_PLY)
                .map(|_| MoveBuffers::default())
                .collect(),
            quiets_tried: vec![Vec::new(); Score::MAX_PLY as usize + 1],
            excluded: vec![None; Score::MAX_PLY as usize + 1],
            doubles: vec![0; Score::MAX_PLY as usize + 2],
            doubling: false,
            tt,
            ordering,
            root_index: 0,
            null_ply: None,
            stopped: false,
            stop: None,
            ponder: None,
            noise: None,
            variety: None,
        }
    }

    /// The search also ends, as soon as it can, once `stop` gets set
    #[must_use]
    pub fn stopped_by(self, stop: &'search AtomicBool) -> Self {
        Self {
            stop: Some(stop),
            ..self
        }
    }

    /// A search on the opponent's time, whose clock `ponder` holds until `ponderhit`
    #[must_use]
    pub fn pondering(self, ponder: &'search Ponder) -> Self {
        Self {
            ponder: Some(ponder),
            ..self
        }
    }

    #[must_use]
    pub fn with_variety(self, variety: Variety) -> Self {
        Self {
            variety: Some(variety),
            ..self
        }
    }

    #[must_use]
    pub fn with_eval_noise(self, noise: EvalNoise) -> Self {
        Self {
            noise: Some(noise),
            ..self
        }
    }

    /// After a `ponderhit`, whether the time from the `go`, pondering included, is past
    /// what the move was meant to take: the iterations already done answer, rather than
    /// one that started deep while pondering and would run to the hard limit
    fn pondered_enough(&self) -> bool {
        self.ponder.is_some_and(Ponder::was_hit)
            && self.budget.soft.is_some_and(|soft| Instant::now() >= soft)
    }

    /// The time the budget's deadlines get compared with: none while pondering
    fn clock(&self) -> Option<Instant> {
        let now = Instant::now();
        self.ponder.map_or(Some(now), |ponder| ponder.clock(now))
    }

    /// How many positions the searches so far have visited.
    pub fn nodes(&self) -> u64 {
        self.nodes
    }

    /// The score of the root for the side to move, from the last iteration that
    /// finished: an interrupted one only has a bound
    pub fn score(&self) -> Option<Score> {
        self.completed_score
    }

    /// The best move of the last iteration that finished, whatever a variety plays
    pub fn best_move(&self) -> Option<Move> {
        self.completed_best
    }

    fn push_hash(&mut self, hash: ZobristHash) {
        self.hashes.push(hash);
    }

    fn pop_hash(&mut self) {
        self.hashes.pop();
    }

    /// The score of `board` for the side to move, searched `depth` plies deep, only as
    /// precisely as the window (alpha, beta) needs:
    /// - alpha is what the side to move already has for sure elsewhere on the way from the
    ///   root, so a score at or below it won't change its choice
    /// - beta is what the opponent already has for sure elsewhere, so it won't let the game
    ///   come here if this position is worth that much: the search stops as soon as a move
    ///   reaches it
    ///
    /// Fail soft: a score outside the window is a bound (see [`Bound`]), at most that when
    /// <= alpha, at least that when >= beta. The children get (-beta, -alpha), since what
    /// one side has for sure is the limit of the other.
    fn negamax(&mut self, mut node: NodeInfo<'_>) -> Score {
        if self.check_hard_budget() {
            return Score::DRAW;
        }

        if let Some(score) = self.check_draw(node.board, node.ply) {
            self.nodes += 1;
            return score;
        }
        if node.depth == 0 {
            return self.quiescence(node);
        }
        self.nodes += 1;
        if node.ply >= Score::MAX_PLY {
            return self.evaluate(node);
        }

        // in check it says nothing: every evasion has to be searched. Before the probe,
        // as in quiescence: 1.4% faster on Zen 4, 2.3% on Graviton4 and 2.9% on the M4
        let in_check = node.in_check;
        let raw_eval = (!node.in_check).then(|| self.evaluate(node));

        // the entry is of the search with the excluded move, which this one must answer
        // without
        let excluded = self.excluded[node.ply as usize];
        let entry = if excluded.is_some() {
            None
        } else {
            self.tt.probe(node.board.hash())
        };
        if let Some(score) = self.tt_cut(entry, node) {
            return score;
        }
        let tt_move = entry.and_then(|e| e.best_move);

        // internal iterative reduction: without a move from the table, the order is a
        // guess, and the node probably wasn't important before. A shallower search is
        // cheaper, and leaves a move for the next iteration
        let iir = entry.is_none_or(|e| e.best_move.is_none() || e.depth == 0);
        if iir && excluded.is_none() && node.depth >= IIR_MIN_DEPTH {
            node.depth -= 1;
        }

        let static_eval = raw_eval.map(|eval| entry.map_or(eval, |entry| entry.refine(eval)));
        // the raw one, so that `improving` compares two evals, not an eval with a score
        self.static_evals[node.ply as usize] = raw_eval;
        node.improving = self.is_improving(node.ply, raw_eval);

        if let Some(eval) = static_eval
            && let Some(score) = Self::reverse_futility_pruning(node, eval).or_else(|| {
                excluded
                    .is_none()
                    .then(|| self.null_move_pruning(node, eval))
                    .flatten()
            })
        {
            return score;
        }

        let extension = match self.singular(node, entry) {
            Singular::Cut(score) => return score,
            Singular::Extend(plies) => plies,
            Singular::Reduce => -1,
            Singular::No => 0,
        };
        if self.stopped {
            return Score::DRAW;
        }

        let mut best = -Score::INF;
        let original_alpha = node.alpha;
        let mut best_move = None;
        let ply = node.ply as usize;
        let mut quiets_tried = mem::take(&mut self.quiets_tried[ply]);
        quiets_tried.clear();

        let buffers = mem::take(&mut self.move_buffers[ply]);
        let mut moves = if node.depth <= DEFER_QUIETS_MAX_DEPTH {
            NodePicker::deferred(node.board, tt_move, self.ordering, node.ply, buffers)
        } else {
            NodePicker::new(node.board, tt_move, self.ordering, node.ply, buffers)
        };
        let mut legal_moves = 0;
        let info = node.board.check_info(in_check);

        while let Some(mv) = moves.next(node.board, self.ordering) {
            // decided before making the move, since most moves that get here are pruned
            let gives_check = node.board.gives_check_with(mv, &info);
            if Some(mv) == excluded || !node.board.is_legal_with(mv, &info) {
                continue;
            }
            if static_eval.is_some_and(|eval| {
                futility::prunes_quiet(node, eval, best, quiets_tried.len(), mv, gives_check)
            }) || futility::prunes_by_see(node, best, mv, gives_check)
            {
                legal_moves += 1;
                continue;
            }

            let next = node.board.make_move(mv);
            let idx = legal_moves;
            legal_moves += 1;

            let searched = if Some(mv) == tt_move {
                self.doubling = extension == 2;
                NodeInfo {
                    depth: node.depth.saturating_add_signed(extension),
                    ..node
                }
            } else {
                node
            };
            let score = self.search_move(searched, mv, idx, &next, gives_check);

            if self.stopped {
                break;
            }

            match node.update(&mut best, score) {
                Outcome::Worse => (),
                Outcome::Raised => {
                    best_move = Some(mv);
                }
                Outcome::Cut => {
                    best_move = Some(mv);
                    self.ordering.on_beta_cutoff(node, mv, &quiets_tried);
                    break;
                }
            }
            if mv.is_quiet() {
                quiets_tried.push(mv);
            }
        }
        self.move_buffers[ply] = moves.finish(self.ordering);
        self.quiets_tried[ply] = quiets_tried;

        if legal_moves == 0 {
            best = if excluded.is_some() {
                // the excluded move may be the only one
                original_alpha
            } else if in_check {
                Score::mated_in(node.ply)
            } else {
                Score::DRAW
            };
        }

        // without the excluded move, the score isn't the one of the position
        if !self.stopped && excluded.is_none() {
            let bound = Bound::new(best, original_alpha, node.beta);
            self.store(node, best, bound, best_move);

            // a capture changes the material, which the eval can't be blamed for, and
            // a bound only teaches when the eval is on its wrong side
            if let Some(eval) = raw_eval
                && best_move.is_none_or(|mv| mv.is_quiet())
                && !best.is_mate()
                && match bound {
                    Bound::Exact => true,
                    Bound::Lower => best > eval,
                    Bound::Upper => best < eval,
                }
            {
                let error = i32::from(best.centipawns().unwrap_or(0))
                    - i32::from(eval.centipawns().unwrap_or(0));
                self.ordering
                    .corrections
                    .update(node.board, node.depth, error);
            }
        }

        best
    }

    /// Searches only captures, and every evasion when in check, until
    /// the position is quiet: the static eval is only reliable where nothing hangs
    fn quiescence(&mut self, mut node: NodeInfo<'_>) -> Score {
        if self.check_hard_budget() {
            return Score::DRAW;
        }

        if node.ply > self.seldepth {
            self.seldepth = node.ply;
        }
        if node.ply >= Score::MAX_PLY {
            self.nodes += 1;
            return self.evaluate(node);
        }
        if node.in_check {
            // If we're in check, we need to check all possible responses, not just captures
            return self.negamax(NodeInfo { depth: 1, ..node });
        }
        self.nodes += 1;

        let original_alpha = node.alpha;

        // before the probe, even if it then cuts: it gives the prefetch time to arrive,
        // and the search was 5.6% faster for it
        let eval = self.evaluate(node);

        let entry = self.tt.probe(node.board.hash());
        if let Some(score) = self.tt_cut(entry, node) {
            return score;
        }
        let tt_move = entry.and_then(|e| e.best_move);

        let static_eval = entry.map_or(eval, |entry| entry.refine(eval));
        if static_eval >= node.beta {
            // Not capturing is already too good for the opponent. No point in continuing
            self.store(node, static_eval, Bound::Lower, None);
            return static_eval;
        }
        if static_eval > node.alpha {
            node.alpha = static_eval;
        }

        let ply = node.ply as usize;
        let buffers = mem::take(&mut self.move_buffers[ply]);
        let mut best = static_eval;
        let mut best_move = None;
        let mut moves =
            MovePicker::new_captures(node.board, tt_move, buffers).into_iterator(node.board);

        // only worked out once a capture comes, since most nodes here have none
        let mut info = None;
        for mv in moves.by_ref() {
            // not in check: that goes to negamax
            let info = info.get_or_insert_with(|| node.board.check_info(false));
            if !node.board.is_legal_with(mv, info) {
                continue;
            }
            let gives_check = node.board.gives_check_with(mv, info);
            let next = node.board.make_move(mv);

            let score = self.quiescence_child(node.board, node.child(&next, gives_check), mv);

            if self.stopped {
                break;
            }

            match node.update(&mut best, score) {
                Outcome::Worse => (),
                Outcome::Raised => {
                    best_move = Some(mv);
                }
                Outcome::Cut => {
                    best_move = Some(mv);
                    break;
                }
            }
        }
        self.move_buffers[ply] = moves.into_buffers();

        if !self.stopped {
            let bound = Bound::new(best, original_alpha, node.beta);
            self.store(node, best, bound, best_move);
        }

        best
    }

    /// Whether the move of `entry` is singular at `node`: the only one that comes near
    /// its score, which a shallower search of the other moves, on a null window a
    /// little below it, tells. That move is worth a ply more. And when the others reach
    /// even beta, the node fails high whatever the move does (multi-cut)
    fn singular(&mut self, node: NodeInfo<'_>, entry: Option<Entry>) -> Singular {
        let ply = node.ply as usize;
        let Some(entry) = entry else {
            return Singular::No;
        };
        let score = entry.score.from_tt(node.ply);
        if node.ply == 0
            || node.depth < SINGULAR_MIN_DEPTH
            || entry.best_move.is_none()
            || entry.bound == Bound::Upper
            || u32::from(entry.depth) + SINGULAR_DEPTH_MARGIN < node.depth
            || score.is_mate()
            // forcing lines would extend each other without end
            || node.ply >= 2 * (self.completed_depth + 1)
        {
            return Singular::No;
        }

        let singular_beta = score - (node.depth as i32 * SINGULAR_MARGIN / 64) as i16;
        let verification = NodeInfo {
            depth: (node.depth - 1) / 2,
            alpha: singular_beta - 1,
            beta: singular_beta,
            ..node
        };
        self.excluded[ply] = entry.best_move;
        let others = self.negamax(verification);
        self.excluded[ply] = None;

        if self.stopped {
            Singular::No
        } else if others < singular_beta - SINGULAR_DOUBLE_MARGIN
            && !node.is_pv()
            && self.doubles[ply] < SINGULAR_MAX_DOUBLES
        {
            Singular::Extend(2)
        } else if others < singular_beta {
            Singular::Extend(1)
        } else if singular_beta >= node.beta {
            Singular::Cut(singular_beta)
        } else if score >= node.beta {
            Singular::Reduce
        } else {
            Singular::No
        }
    }

    fn store(&mut self, node: NodeInfo<'_>, score: Score, bound: Bound, best_move: Option<Move>) {
        let score = score.to_tt(node.ply);
        self.tt
            .store(node.board.hash(), node.depth, score, bound, best_move);
    }

    /// The score of `child`, reached by `mv` (`None` passes), for the side to move here
    fn search_child(&mut self, parent: &Board, child: NodeInfo<'_>, mv: Option<Move>) -> Score {
        self.enter(parent, &child, mv);
        let score = -self.negamax(child);
        self.leave();
        score
    }

    /// The same, for a capture of the quiescence
    fn quiescence_child(&mut self, parent: &Board, child: NodeInfo<'_>, mv: Move) -> Score {
        self.enter(parent, &child, Some(mv));
        let score = -self.quiescence(child);
        self.leave();
        score
    }

    fn enter(&mut self, parent: &Board, child: &NodeInfo<'_>, mv: Option<Move>) {
        self.tt.prefetch(child.board.hash());
        self.accumulators.push(parent, child.board, mv);
        self.ordering.enter(child.ply, parent, mv);
        let doubling = mem::take(&mut self.doubling);
        self.doubles[child.ply as usize] =
            self.doubles[child.ply as usize - 1] + u8::from(doubling);
        self.push_hash(child.board.hash());
    }

    fn leave(&mut self) {
        self.pop_hash();
        self.accumulators.pop();
    }

    fn current_accumulators(&self) -> &Accumulators {
        self.accumulators.current()
    }

    /// Whether `static_eval`, of the node `ply` plies deep, is above the one of the same
    /// side two plies up, or four when that one was in check
    fn is_improving(&self, ply: u32, static_eval: Option<Score>) -> bool {
        let Some(eval) = static_eval else {
            return false;
        };
        let ply = ply as usize;
        let earlier = [2, 4]
            .into_iter()
            .filter(|&back| back <= ply)
            .find_map(|back| self.static_evals[ply - back]);
        earlier.is_none_or(|earlier| eval > earlier)
    }

    /// `node` has to be the current one, whose accumulators are on top
    fn evaluate(&self, node: NodeInfo<'_>) -> Score {
        let score = eval::evaluate(node.board, self.current_accumulators());
        let score = self
            .noise
            .map_or(score, |noise| noise.apply(node.board, score));
        self.ordering.corrections.correct(node.board, score)
    }

    fn check_hard_budget(&mut self) -> bool {
        if self.stopped {
            return true;
        }
        if self.completed_depth == 0 {
            return false;
        }
        if self.budget.nodes.is_some_and(|nodes| self.nodes() >= nodes) {
            self.stopped = true
        }
        if self.nodes.is_multiple_of(2048)
            && (self
                .budget
                .hard
                .is_some_and(|hard| self.clock().is_some_and(|now| now >= hard))
                || self.pondered_enough()
                || self.stop.is_some_and(|stop| stop.load(Ordering::Relaxed)))
        {
            self.stopped = true;
        }

        self.stopped
    }

    /// The score of the table entry for `board` when it can stand for this search: deep
    /// enough, with a bound the window can use (see [`Bound`]), not at the root, which has
    /// to return a move, and not for a position that already appeared, whose score may
    /// depend on the way to it
    fn tt_cut(&self, entry: Option<Entry>, node: NodeInfo<'_>) -> Option<Score> {
        let entry = entry?;
        if node.ply == 0
            || node.is_pv()
            || u32::from(entry.depth) < node.depth
            || self.has_appeared(node.board)
        {
            return None;
        }

        let score = entry.score.from_tt(node.ply);
        let usable = match entry.bound {
            Bound::Exact => true,
            Bound::Lower => score >= node.beta,
            Bound::Upper => score <= node.alpha,
        };
        usable.then_some(score)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_utils::{
        BACK_RANK, KIWIPETE, MATE_IN_ONE, MATED, PERFT_POSITIONS, STALEMATED, board, both_colors,
        mirror_fen, mirror_uci, static_eval, variant_board,
    };

    // search

    /// What a search leaves behind
    pub(super) struct Searched {
        pub(super) best: Option<String>,
        /// The `info` lines it wrote
        pub(super) out: String,
        pub(super) nodes: u64,
        pub(super) score: Option<Score>,
    }

    /// Searches `board`, the game `history` behind it, within `budget`
    pub(super) fn search(board: &Board, history: &[ZobristHash], budget: Budget) -> Searched {
        search_with(&mut TranspositionTable::new(1), board, history, budget)
    }

    /// The same, with a table that may remember earlier searches
    fn search_with(
        tt: &mut TranspositionTable,
        board: &Board,
        history: &[ZobristHash],
        budget: Budget,
    ) -> Searched {
        let mut ordering = MoveOrdering::new();
        let mut searcher = Searcher::new(budget, tt, &mut ordering);
        let mut out = Vec::new();
        let best = searcher.search_root(board, history, &mut out).unwrap();
        Searched {
            best: best.map(Move::to_uci),
            out: String::from_utf8(out).unwrap(),
            nodes: searcher.nodes(),
            score: searcher.score(),
        }
    }

    /// Runs `f` on a searcher with a fresh table and ordering
    pub(super) fn with_searcher<R>(budget: Budget, f: impl FnOnce(&mut Searcher) -> R) -> R {
        let mut tt = TranspositionTable::new(1);
        let mut ordering = MoveOrdering::new();
        f(&mut Searcher::new(budget, &mut tt, &mut ordering))
    }

    pub(super) fn best_move(fen: &str, depth: u32) -> Option<String> {
        search(&board(fen), &[], Budget::depth(Some(depth))).best
    }

    /// The stacks of `board` as `search_root` sets them up
    fn start_at(searcher: &mut Searcher, board: &Board) {
        searcher.push_hash(board.hash());
        searcher.accumulators.reset(board);
    }

    /// The score of `fen` for the side to move, searched to `depth` as the engine does:
    /// iterations from depth 1, each ordered by the table the last one left
    pub(super) fn score(fen: &str, depth: u32) -> Score {
        score_with(&mut TranspositionTable::new(1), fen, depth)
    }

    /// The same, with a table that may remember earlier searches.
    fn score_with(tt: &mut TranspositionTable, fen: &str, depth: u32) -> Score {
        search_with(tt, &board(fen), &[], Budget::depth(Some(depth)))
            .score
            .expect("depth 1 always finishes")
    }

    /// What `negamax` makes of `fen` as a lone node `depth` plies deep, without the
    /// iterations of the root: for what a single node does, as quiescence at depth 0
    fn node_score(fen: &str, depth: u32) -> Score {
        let board = board(fen);
        with_searcher(Budget::depth(Some(depth)), |searcher| {
            start_at(searcher, &board);
            searcher.negamax(NodeInfo::new(&board, depth, 0, -Score::INF, Score::INF))
        })
    }

    /// `expected` must be the best move of `fen`, and its mirror the best move of
    /// the mirrored position, so every rule is checked for both colors.
    pub(super) fn assert_best(fen: &str, depth: u32, expected: &str) {
        assert_eq!(best_move(fen, depth).as_deref(), Some(expected), "{fen}");

        let mirrored = mirror_fen(fen);
        assert_eq!(
            best_move(&mirrored, depth),
            Some(mirror_uci(expected)),
            "{mirrored}"
        );
    }

    /// Like `assert_best`, for a move that must not be played.
    fn assert_avoids(fen: &str, depth: u32, avoided: &str) {
        assert_ne!(best_move(fen, depth).as_deref(), Some(avoided), "{fen}");

        let mirrored = mirror_fen(fen);
        assert_ne!(
            best_move(&mirrored, depth),
            Some(mirror_uci(avoided)),
            "{mirrored}"
        );
    }

    #[test]
    fn takes_a_hanging_queen() {
        for depth in 1..=3 {
            assert_best("4k3/8/8/3q4/8/8/3R4/4K3 w - - 0 1", depth, "d2d5");
        }
    }

    #[test]
    fn avoids_a_poisoned_capture() {
        // Qxd5 wins a pawn and loses the queen to exd5, which only quiescence sees at depth 1
        for depth in 1..=3 {
            assert_avoids("4k3/8/4p3/3p4/8/8/8/3QK3 w - - 0 1", depth, "d1d5");
        }
    }

    #[test]
    fn finds_mate_in_one() {
        // at depth 1 the mated side is already in quiescence, in check without evasions
        for depth in 1..=3 {
            assert_best(MATE_IN_ONE, depth, "a1a8");
        }
    }

    #[test]
    fn the_king_escapes_by_taking_its_own_pieces_in_the_variant() {
        for fen in both_colors(BACK_RANK) {
            for depth in 1..=4 {
                let board = variant_board(&fen);
                let searched = search(&board, &[], Budget::depth(Some(depth)));
                let best = searched.best.expect("the king has moves");
                assert!(["g1f2", "g1g2", "g1h2", "g8f7", "g8g7", "g8h7"].contains(&best.as_str()));
                assert!(
                    searched.score.unwrap() > -Score::MAX_EVAL,
                    "{fen} at {depth}"
                );
            }
        }
        // Ra8 no longer mates: Kxf7
        for fen in both_colors(MATE_IN_ONE) {
            let board = variant_board(&fen);
            let searched = search(&board, &[], Budget::depth(Some(3)));
            assert!(searched.score.unwrap() < Score::MAX_EVAL, "{fen}");
        }
    }

    #[test]
    fn avoids_walking_into_mate() {
        // Rxa6 wins a knight, and then Re1 is mate, at depth 2 found by quiescence
        for depth in 2..=3 {
            assert_avoids("4r1k1/5ppp/n7/8/8/8/5PPP/R5K1 w - - 0 1", depth, "a1a6");
        }
    }

    #[test]
    fn prefers_the_fastest_mate() {
        // Qf8 mates now, other moves still mate in 2
        assert_best("7k/8/6K1/8/8/8/8/5Q2 w - - 0 1", 4, "f1f8");
    }

    #[test]
    fn does_not_stalemate_when_winning() {
        // Qc7 leaves the king on a8 without moves
        for depth in 1..=3 {
            assert_avoids("k7/8/1Q6/8/8/8/8/7K w - - 0 1", depth, "b6c7");
        }
    }

    #[test]
    fn mate_and_stalemate_scores() {
        for fen in both_colors(MATED) {
            assert_eq!(node_score(&fen, 1), Score::mated_in(0), "{fen}");
        }
        for fen in both_colors(STALEMATED) {
            assert_eq!(node_score(&fen, 1), Score::DRAW, "{fen}");
        }
        // one ply until the mate
        for fen in both_colors(MATE_IN_ONE) {
            assert_eq!(score(&fen, 2), Score::mate_in(1), "{fen}");
        }
    }

    // transposition table

    #[test]
    fn mates_from_the_tt_keep_their_distance() {
        // the second search finds the mates of the first one in the table, stored
        // plies away from the root
        // deep enough for both colors, whose moves come in another order, and so get
        // pruned differently near the horizon
        for (fen, depth, mate) in [
            (MATE_IN_ONE, 2, Score::mate_in(1)),
            ("7k/8/5K2/8/8/8/8/6R1 w - - 0 1", 8, Score::mate_in(3)), // Kf7 Kh7 Rh1#
        ] {
            for fen in both_colors(fen) {
                let mut tt = TranspositionTable::new(1);
                assert_eq!(score_with(&mut tt, &fen, depth), mate, "{fen}");
                assert_eq!(score_with(&mut tt, &fen, depth), mate, "{fen}");
            }
        }
    }

    #[test]
    fn a_slower_mate_than_alpha_is_an_upper_bound() {
        // at ply 3 the mate in 1 is 4 plies from the root, short of an alpha of mate in 3
        // plies: a fail low, even though the stored score, counted from the node, is a
        // mate in 1 ply
        let board = board(MATE_IN_ONE);
        with_searcher(Budget::depth(None), |searcher| {
            start_at(searcher, &board);
            let node = NodeInfo::new(&board, 2, 3, Score::mate_in(3), Score::INF);
            assert_eq!(searcher.negamax(node), Score::mate_in(4));
            assert_eq!(searcher.tt.probe(board.hash()).unwrap().bound, Bound::Upper);
        });
    }

    /// What `tt_cut` makes of an entry with `bound` at depth 5, for a node at ply 1
    /// and depth 5 inside the window (alpha, beta).
    fn tt_cutoff(bound: Bound, score: i32, alpha: i32, beta: i32) -> Option<Score> {
        let board = board(Board::STARTPOS);
        with_searcher(Budget::depth(None), |searcher| {
            searcher
                .tt
                .store(board.hash(), 5, Score::new(score), bound, None);
            // as in the search, the node is on the stack of hashes when it's probed
            searcher.push_hash(board.hash());
            let entry = searcher.tt.probe(board.hash());
            let node = NodeInfo::new(&board, 5, 1, Score::new(alpha), Score::new(beta));
            searcher.tt_cut(entry, node)
        })
    }

    /// The score `tt_cut` cuts with for `board` at `depth` and `ply`, on a null window
    /// at a draw
    fn tt_cut_at(searcher: &Searcher, board: &Board, depth: u32, ply: u32) -> Option<Score> {
        let entry = searcher.tt.probe(board.hash());
        let node = NodeInfo::new(board, depth, ply, Score::DRAW, Score::new(1));
        searcher.tt_cut(entry, node)
    }

    #[test]
    fn the_bound_decides_the_cutoff() {
        // the value is exactly 100
        assert_eq!(
            tt_cutoff(Bound::Exact, 100, 150, 151),
            Some(Score::new(100))
        );
        assert_eq!(tt_cutoff(Bound::Exact, 100, 49, 50), Some(Score::new(100)));
        // at least 100: it's enough when beta is below
        assert_eq!(tt_cutoff(Bound::Lower, 100, 49, 50), Some(Score::new(100)));
        assert_eq!(tt_cutoff(Bound::Lower, 100, 199, 200), None);
        // at most 100: it's enough when alpha is above
        assert_eq!(
            tt_cutoff(Bound::Upper, 100, 150, 151),
            Some(Score::new(100))
        );
        assert_eq!(tt_cutoff(Bound::Upper, 100, 99, 100), None);
    }

    #[test]
    fn the_principal_variation_never_cuts() {
        assert_eq!(tt_cutoff(Bound::Exact, 100, 0, 200), None);
        assert_eq!(tt_cutoff(Bound::Lower, 100, 0, 50), None);
        assert_eq!(tt_cutoff(Bound::Upper, 100, 150, 200), None);
    }

    #[test]
    fn only_a_deep_enough_entry_cuts() {
        let board = board(Board::STARTPOS);
        with_searcher(Budget::depth(None), |searcher| {
            searcher
                .tt
                .store(board.hash(), 2, Score::new(30), Bound::Exact, None);
            searcher.push_hash(board.hash());

            assert_eq!(tt_cut_at(searcher, &board, 2, 1), Some(Score::new(30)));
            // too shallow to stand for a search of depth 3, though its move still goes first
            assert_eq!(tt_cut_at(searcher, &board, 3, 1), None);
            // and the root never cuts, it has to return a move
            assert_eq!(tt_cut_at(searcher, &board, 2, 0), None);
        });
    }

    /// What `singular` says of `fen`, searched 8 plies deep one ply from the root, with
    /// `uci` in the table as worth `score`, and whether the entry is still that one
    fn singular_at(fen: &str, uci: &str, score: i32, beta: i32) -> (Singular, bool) {
        let board = board(fen);
        let mv = crate::test_utils::find_move(&board, uci);
        with_searcher(Budget::depth(None), |searcher| {
            start_at(searcher, &board);
            searcher
                .tt
                .store(board.hash(), 8, Score::new(score), Bound::Lower, Some(mv));
            let entry = searcher.tt.probe(board.hash());
            let node = NodeInfo::new(&board, 8, 1, Score::new(beta - 1), Score::new(beta));

            let singular = searcher.singular(node, entry);
            let kept = searcher.tt.probe(board.hash()).and_then(|e| e.best_move) == Some(mv);
            (singular, kept)
        })
    }

    #[test]
    fn the_only_move_that_holds_is_singular() {
        // taking the queen is all there is, by far: two plies more off the principal variation
        let queen_hangs = "4k3/8/8/8/8/5q2/6P1/4K3 w - - 0 1";
        assert_eq!(
            singular_at(queen_hangs, "g2f3", 100, 500),
            (Singular::Extend(2), true)
        );
    }

    #[test]
    fn many_moves_that_reach_beta_cut_without_the_one_of_the_table() {
        // a queen up whatever White plays
        let winning = "4k3/8/8/8/8/8/3Q4/4K3 w - - 0 1";
        let (singular, kept) = singular_at(winning, "d2d4", 300, 100);
        assert!(matches!(singular, Singular::Cut(_)), "{singular:?}");
        assert!(kept);
    }

    #[test]
    fn a_position_seen_before_does_not_trust_the_table() {
        // the entry may come from a time when a repetition through it wasn't possible
        let board = board("4k3/8/8/8/8/8/8/R3K3 w - - 10 30");
        with_searcher(Budget::depth(None), |searcher| {
            searcher
                .tt
                .store(board.hash(), 5, Score::new(500), Bound::Exact, None);

            searcher.push_hash(board.hash());
            assert_eq!(tt_cut_at(searcher, &board, 5, 1), Some(Score::new(500)));

            // two moves of each side later, the same position
            for _ in 0..3 {
                searcher.push_hash(ZobristHash::empty());
            }
            searcher.push_hash(board.hash());
            assert_eq!(tt_cut_at(searcher, &board, 5, 1), None);
        });
    }

    #[test]
    fn an_interrupted_node_is_not_stored() {
        // the node limit stops the search in the middle of the moves of the root
        let board = board(KIWIPETE);
        with_searcher(Budget::depth(Some(6)).with_nodes(1000), |searcher| {
            searcher.completed_depth = 1; // the first iteration is never stopped
            start_at(searcher, &board);
            searcher.negamax(NodeInfo::new(&board, 6, 0, -Score::INF, Score::INF));

            assert!(searcher.stopped);
            assert!(searcher.tt.probe(board.hash()).is_none());
        });
    }

    #[test]
    fn mirrored_positions_have_the_same_score() {
        for fen in PERFT_POSITIONS {
            let mirrored = mirror_fen(fen);
            // deeper, the children prune their late moves, and which moves come late
            // depends on the order of generation when the ordering ties, which the
            // mirror doesn't keep
            for depth in 0..=1 {
                assert_eq!(
                    node_score(fen, depth),
                    node_score(&mirrored, depth),
                    "{fen} vs {mirrored} at depth {depth}"
                );
            }
        }
    }

    // quiescence, which is all a depth 0 search does

    #[test]
    fn quiescence_sees_the_recapture() {
        // Black is a queen down, but exd5 takes it back
        for fen in both_colors("4k3/8/4p3/3Q4/8/8/8/4K3 b - - 0 1") {
            assert!(static_eval(&board(&fen)) < Score::new(-500), "{fen}");
            assert!(node_score(&fen, 0) > Score::DRAW, "{fen}");
        }
    }

    #[test]
    fn quiescence_stands_pat_when_captures_lose() {
        // the only capture, Qxd5, loses the queen, so not capturing keeps the static eval
        for fen in both_colors("4k3/8/4p3/3p4/8/8/8/3QK3 w - - 0 1") {
            assert_eq!(node_score(&fen, 0), static_eval(&board(&fen)), "{fen}");
        }
    }

    #[test]
    fn no_stand_pat_in_check() {
        // Black is up the exchange, but Nc7+ forks king and rook: the king must move and
        // Nxa8 follows, which standing pat on the static eval would miss. The pawns keep
        // the knight from being a dead draw afterwards
        for fen in both_colors("r3k3/2N4p/8/8/8/8/7P/7K b - - 0 1") {
            // a network may see some of the fork, but not all
            assert!(static_eval(&board(&fen)) > Score::DRAW, "{fen}");
            assert!(node_score(&fen, 0) < Score::new(-100), "{fen}");
        }
    }

    #[test]
    fn quiescence_sees_mate() {
        // checkmated right at the horizon
        for fen in both_colors(MATED) {
            assert_eq!(node_score(&fen, 0), Score::mated_in(0), "{fen}");
        }
    }
}
