use std::iter;

use crate::{
    attacks::{
        KING_ATTACKS, KNIGHT_ATTACKS, PAWN_ATTACKS, attacks, between, bishop_attacks, line,
        rook_attacks,
    },
    bitboard::BitBoard,
    board::Board,
    castling::CastlingRights,
    chess_move::{AbstractMove, Move, MoveKind, PromotionPiece},
    piece::{Color, Piece, PieceKind},
    square::{Delta, Square},
};

#[derive(Debug)]
pub struct IllegalMoveError;

/// What decides, for every move of a position, whether it's legal and whether it checks,
/// worked out once for all of them
#[derive(Debug, Clone, Copy)]
pub struct CheckInfo {
    king: Square,
    /// Their pieces that attack our king
    checkers: BitBoard,
    /// Ours alone between our king and a slider of theirs: they can only move along that
    /// line
    pinned: BitBoard,
    their_king: Square,
    /// Ours alone between their king and a slider of ours: leaving that line checks
    discoverers: BitBoard,
    /// By kind, the squares from where a piece of ours attacks their king
    check_squares: [BitBoard; 6],
}

/// Which pawn pushes to generate: the ones that promote are noisy, the others quiet
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pushes {
    All,
    Quiet,
    Promotions,
}

impl Board {
    /// The captures, then the promotions that don't capture
    #[cfg(test)]
    pub fn generate_noisy(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(16);
        self.generate_noisy_into(&mut moves);
        moves
    }

    /// The moves that neither capture nor promote, in the order `generate_moves` has them
    #[cfg(test)]
    pub fn generate_quiets(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(48);
        self.generate_quiets_into(&mut moves);
        moves
    }

    /// The generators that add to `moves`, so that the search can keep its lists
    pub fn generate_captures_into(&self, moves: &mut Vec<Move>) {
        self.generate_piece_moves(self.by_color(self.side_to_move().oposite()), moves);
        self.generate_pawn_captures(moves);
    }

    pub fn generate_noisy_into(&self, moves: &mut Vec<Move>) {
        self.generate_captures_into(moves);
        self.generate_pawn_pushes(Pushes::Promotions, moves);
    }

    /// The king's captures of its own pieces come with these: they win nothing, so they
    /// stay out of quiescence and of the order by victim
    pub fn generate_quiets_into(&self, moves: &mut Vec<Move>) {
        self.generate_piece_moves(!self.all_pieces_bb(), moves);
        self.generate_castling(moves);
        self.generate_pawn_pushes(Pushes::Quiet, moves);
        self.generate_self_captures(moves);
    }

    pub fn generate_moves(&self) -> Vec<Move> {
        let mut moves = Vec::with_capacity(64);
        self.generate_piece_moves(BitBoard::FULL, &mut moves);
        self.generate_pawn_captures(&mut moves);
        self.generate_castling(&mut moves);
        self.generate_pawn_pushes(Pushes::All, &mut moves);
        self.generate_self_captures(&mut moves);

        moves
    }

    /// Whether the king may take a piece of its own: only in the variant, to get out of
    /// check
    fn king_may_take_own(&self) -> bool {
        self.king_self_capture() && self.is_in_check(self.side_to_move())
    }

    fn generate_self_captures(&self, moves: &mut Vec<Move>) {
        if !self.king_may_take_own() {
            return;
        }
        let us = self.side_to_move();
        let king = self.king(us);
        for to in KING_ATTACKS[king] & self.by_color(us) {
            moves.push(Move::new(king, to, MoveKind::Capture));
        }
    }

    /// The moves of every piece but the pawns, to the squares of `allowed`
    fn generate_piece_moves(&self, allowed: BitBoard, moves: &mut Vec<Move>) {
        let us = self.side_to_move();
        let our_pieces = self.by_color(us);
        let occupied = self.all_pieces_bb();

        let kinds = [
            PieceKind::Knight,
            PieceKind::Bishop,
            PieceKind::Rook,
            PieceKind::Queen,
            PieceKind::King,
        ];
        for kind in kinds {
            let piece = Piece::new(us, kind);
            for from in self.pieces(piece) {
                let targets = attacks(piece, from, occupied) & !our_pieces & allowed;
                for to in targets {
                    moves.push(Move::new(
                        from,
                        to,
                        if self.piece_at(to).is_some() {
                            MoveKind::Capture
                        } else {
                            MoveKind::Normal
                        },
                    ));
                }
            }
        }
    }

    fn generate_pawn_captures(&self, moves: &mut Vec<Move>) {
        let us = self.side_to_move();
        let them = us.oposite();
        let pawns = self.pieces(Piece::new(us, PieceKind::Pawn));

        for from in pawns {
            for to in PAWN_ATTACKS[us][from] & self.by_color(them) {
                self.add_pawn_moves(from, to, moves);
            }
        }

        if let Some(to) = self.en_passant() {
            for from in PAWN_ATTACKS[them][to] & pawns {
                moves.push(Move::new(from, to, MoveKind::EnPassant))
            }
        }
    }

    fn generate_castling(&self, moves: &mut Vec<Move>) {
        let us = self.side_to_move();
        let them = us.oposite();
        let occupied = self.all_pieces_bb();

        let castle_checks = [
            (
                Color::White,
                CastlingRights::WHITE_SHORT,
                Square::G1,
                Square::F1.bb() | Square::G1.bb(),
                [Square::F1, Square::G1],
            ),
            (
                Color::White,
                CastlingRights::WHITE_LONG,
                Square::C1,
                Square::D1.bb() | Square::C1.bb() | Square::B1.bb(),
                [Square::D1, Square::C1],
            ),
            (
                Color::Black,
                CastlingRights::BLACK_SHORT,
                Square::G8,
                Square::F8.bb() | Square::G8.bb(),
                [Square::F8, Square::G8],
            ),
            (
                Color::Black,
                CastlingRights::BLACK_LONG,
                Square::C8,
                Square::D8.bb() | Square::C8.bb() | Square::B8.bb(),
                [Square::D8, Square::C8],
            ),
        ];

        for (color, right, king_to, must_be_empty, must_not_be_attacked) in castle_checks {
            let king_sq = self.pieces(Piece::new(us, PieceKind::King)).next().unwrap();
            if us == color
                && self.castling().has(right)
                && (must_be_empty & occupied).is_empty()
                && must_not_be_attacked
                    .into_iter()
                    .chain(iter::once(king_sq))
                    .all(|sq| !self.is_square_attacked(sq, them))
            {
                moves.push(Move::new(king_sq, king_to, MoveKind::Castle));
            }
        }
    }

    fn generate_pawn_pushes(&self, pushes: Pushes, moves: &mut Vec<Move>) {
        let us = self.side_to_move();
        let white_to_move = us == Color::White;
        let occupied = self.all_pieces_bb();

        let (starting_rank, delta, needs_empty) = if white_to_move {
            (
                BitBoard::RANK_2,
                Delta::NORTH,
                BitBoard::RANK_3 | BitBoard::RANK_4,
            )
        } else {
            (
                BitBoard::RANK_7,
                Delta::SOUTH,
                BitBoard::RANK_6 | BitBoard::RANK_5,
            )
        };
        let pawns = self.pieces(Piece::new(us, PieceKind::Pawn));
        if pushes != Pushes::Promotions {
            let pawns_on_home = starting_rank & pawns;
            for from in pawns_on_home {
                if BitBoard::FILES[from.file() as usize] & needs_empty & occupied == BitBoard::EMPTY
                {
                    moves.push(Move::new(
                        from,
                        from.offset(delta * 2).unwrap(),
                        MoveKind::DoublePush,
                    ));
                }
            }
        }

        let single_move = if white_to_move {
            pawns << 8
        } else {
            pawns >> 8
        } & !occupied;
        for to in single_move {
            let promotes = to.rank() == 0 || to.rank() == 7;
            let wanted = match pushes {
                Pushes::All => true,
                Pushes::Quiet => !promotes,
                Pushes::Promotions => promotes,
            };
            if wanted {
                let from = to.offset(-delta).unwrap();
                self.add_pawn_moves(from, to, moves);
            }
        }
    }

    pub fn legal_successors(&self) -> impl Iterator<Item = (Move, Board)> + '_ {
        self.generate_moves()
            .into_iter()
            .filter_map(|mv| self.make_legal_move(mv).map(|next| (mv, next)))
    }

    pub fn make_legal_move(&self, mv: Move) -> Option<Board> {
        let next = self.make_move(mv);
        (!next.is_in_check(self.side_to_move())).then_some(next)
    }

    /// Whether `mv`, a generated move, checks the opponent, without making it: from where
    /// the piece lands, or by a slider of ours behind the square it leaves. Castling and en
    /// passant, which move two pieces, still get made
    pub fn gives_check(&self, mv: Move) -> bool {
        if matches!(mv.kind(), MoveKind::Castle | MoveKind::EnPassant) {
            let next = self.make_move(mv);
            return next.is_in_check(next.side_to_move());
        }

        let us = self.side_to_move();
        let (from, to) = (mv.from(), mv.to());
        let king = self.king_square(us.oposite());
        let occupied = (self.all_pieces_bb() ^ from.bb()) | to.bb();
        let piece = match mv.kind() {
            MoveKind::Promotion(promoted) | MoveKind::PromotionCapture(promoted) => {
                Piece::new(us, promoted.to_piece_kind())
            }
            _ => self.piece_at(from).expect("a piece moves"),
        };
        if !(attacks(piece, to, occupied) & king.bb()).is_empty() {
            return true;
        }

        // the king that took its own piece, in the variant, leaves no slider on `to`
        let ours = self.by_color(us) & !from.bb() & !to.bb();
        let diagonal = (self.both(PieceKind::Bishop) | self.both(PieceKind::Queen)) & ours;
        let straight = (self.both(PieceKind::Rook) | self.both(PieceKind::Queen)) & ours;
        !((bishop_attacks(king, occupied) & diagonal) | (rook_attacks(king, occupied) & straight))
            .is_empty()
    }

    /// Whether `mv`, a generated move, leaves the king of the side to move safe, without
    /// making it. Out of check, a move can only open a line to the king, or take the king
    /// where it's attacked. In check, and for en passant, which takes a pawn off another
    /// square, the move still gets made
    #[cfg(test)]
    pub fn is_legal(&self, mv: Move, in_check: bool) -> bool {
        match mv.kind() {
            _ if in_check => return self.make_legal_move(mv).is_some(),
            MoveKind::EnPassant => return self.make_legal_move(mv).is_some(),
            // generated only when the king's way isn't attacked
            MoveKind::Castle => return true,
            _ => (),
        }

        let us = self.side_to_move();
        let them = us.oposite();
        let (from, to) = (mv.from(), mv.to());
        let king = self.king_square(us);
        if from == king {
            // out of check no slider sees the king, so its own square hides nothing
            return self.attackers_by(to, them).is_empty();
        }

        let occupied = (self.all_pieces_bb() ^ from.bb()) | to.bb();
        // what gets taken can't attack anymore
        let theirs = self.by_color(them) & !to.bb();
        let diagonal = (self.both(PieceKind::Bishop) | self.both(PieceKind::Queen)) & theirs;
        let straight = (self.both(PieceKind::Rook) | self.both(PieceKind::Queen)) & theirs;
        ((bishop_attacks(king, occupied) & diagonal) | (rook_attacks(king, occupied) & straight))
            .is_empty()
    }

    /// See [`CheckInfo`]. `in_check` is whether the side to move is, which the search
    /// already knows
    pub fn check_info(&self, in_check: bool) -> CheckInfo {
        let us = self.side_to_move();
        let them = us.oposite();
        let (king, their_king) = (self.king(us), self.king(them));
        let occupied = self.all_pieces_bb();
        let (diagonal, straight) = (
            bishop_attacks(their_king, occupied),
            rook_attacks(their_king, occupied),
        );

        CheckInfo {
            king,
            checkers: if in_check {
                self.attackers_by(king, them)
            } else {
                BitBoard::EMPTY
            },
            pinned: self.lone_blockers(king, them),
            their_king,
            discoverers: self.lone_blockers(their_king, us),
            check_squares: [
                PAWN_ATTACKS[them][their_king],
                KNIGHT_ATTACKS[their_king],
                diagonal,
                straight,
                diagonal | straight,
                BitBoard::EMPTY,
            ],
        }
    }

    /// The pieces of the side to move that are alone between `sq` and a slider of
    /// `sliders` on a line: the lines go through them, and stop at the other side's
    fn lone_blockers(&self, sq: Square, sliders: Color) -> BitBoard {
        let ours = self.by_color(self.side_to_move());
        let theirs = self.by_color(self.side_to_move().oposite());
        let queens = self.pieces(Piece::new(sliders, PieceKind::Queen));
        let snipers = (rook_attacks(sq, theirs)
            & (self.pieces(Piece::new(sliders, PieceKind::Rook)) | queens))
            | (bishop_attacks(sq, theirs)
                & (self.pieces(Piece::new(sliders, PieceKind::Bishop)) | queens));

        let mut blockers = BitBoard::EMPTY;
        for sniper in snipers {
            let between = between(sq, sniper) & ours;
            if between.count_ones() == 1 {
                blockers |= between;
            }
        }
        blockers
    }

    /// Whether the generators give `mv` here, without generating: a move from the table,
    /// which may be of another position, gets tried before the others are generated. The
    /// first half of telling a move is legal: [`Board::is_legal_with`] takes it from there
    pub fn is_pseudo_legal(&self, mv: Move) -> bool {
        let us = self.side_to_move();
        let (from, to) = (mv.from(), mv.to());
        let Some(piece) = self.piece_at(from).filter(|p| p.color() == us) else {
            return false;
        };
        let target = self.piece_at(to);
        if target.is_some_and(|p| p.color() == us)
            && !(piece.kind() == PieceKind::King && self.king_may_take_own())
        {
            return false;
        }
        let is_pawn = piece.kind() == PieceKind::Pawn;
        let forward = if us == Color::White {
            Delta::NORTH
        } else {
            Delta::SOUTH
        };

        match mv.kind() {
            MoveKind::Castle => {
                let mut castles = Vec::new();
                self.generate_castling(&mut castles);
                castles.contains(&mv)
            }
            MoveKind::EnPassant => {
                is_pawn && self.en_passant() == Some(to) && PAWN_ATTACKS[us][from].contains(to)
            }
            MoveKind::DoublePush => {
                let home = if us == Color::White { 1 } else { 6 };
                let over = from.offset(forward);
                is_pawn
                    && from.rank() == home
                    && over.and_then(|sq| sq.offset(forward)) == Some(to)
                    && over.is_some_and(|sq| self.piece_at(sq).is_none())
                    && target.is_none()
            }
            kind => {
                let promotes = is_pawn && (to.rank() == 0 || to.rank() == 7);
                if mv.is_capture() != target.is_some() || mv.is_promotion() != promotes {
                    return false;
                }
                debug_assert!(matches!(
                    kind,
                    MoveKind::Normal
                        | MoveKind::Capture
                        | MoveKind::Promotion(_)
                        | MoveKind::PromotionCapture(_)
                ));
                match (is_pawn, target) {
                    (true, Some(_)) => PAWN_ATTACKS[us][from].contains(to),
                    (true, None) => from.offset(forward) == Some(to),
                    (false, _) => attacks(piece, from, self.all_pieces_bb()).contains(to),
                }
            }
        }
    }

    /// `Board::is_legal`, with what `info` already worked out for this position. Only
    /// en passant, and the king's moves in check, still get made. The second half of
    /// telling a move is legal: `mv` has to be one the generators give, which
    /// [`Board::is_pseudo_legal`] tells for a move that didn't come from them
    pub fn is_legal_with(&self, mv: Move, info: &CheckInfo) -> bool {
        let (from, to) = (mv.from(), mv.to());
        let in_check = !info.checkers.is_empty();
        match mv.kind() {
            MoveKind::EnPassant => return self.make_legal_move(mv).is_some(),
            // generated only out of check, when the king's way isn't attacked
            MoveKind::Castle => return true,
            _ if from == info.king && in_check => return self.make_legal_move(mv).is_some(),
            // out of check no slider sees the king, so its own square hides nothing
            _ if from == info.king => {
                return self
                    .attackers_by(to, self.side_to_move().oposite())
                    .is_empty();
            }
            _ => (),
        }

        if info.pinned.contains(from) && !line(info.king, from).contains(to) {
            return false;
        }
        let mut checkers = info.checkers;
        match (checkers.next(), checkers.next()) {
            (None, _) => true,
            // capture the checker or block it. A pinned piece can do neither: the lines
            // through the king only cross on it
            (Some(checker), None) => (between(info.king, checker) | checker.bb()).contains(to),
            // only the king can get out of a double check
            (Some(_), Some(_)) => false,
        }
    }

    /// [`Board::gives_check`], with what `info` already worked out for this position.
    /// Castling, en passant and promotions, which change more than one piece of a line,
    /// still go the long way
    pub fn gives_check_with(&self, mv: Move, info: &CheckInfo) -> bool {
        if !matches!(
            mv.kind(),
            MoveKind::Normal | MoveKind::DoublePush | MoveKind::Capture
        ) {
            return self.gives_check(mv);
        }
        let (from, to) = (mv.from(), mv.to());
        let kind = self.piece_at(from).expect("a piece moves").kind();
        info.check_squares[kind].contains(to)
            || (info.discoverers.contains(from) && !line(info.their_king, from).contains(to))
    }

    fn king_square(&self, color: Color) -> Square {
        self.pieces(Piece::new(color, PieceKind::King))
            .next()
            .expect("a king on the board")
    }

    pub fn resolve_move(&self, mv: AbstractMove) -> Result<(Move, Board), IllegalMoveError> {
        for (legal, next) in self.legal_successors() {
            if mv.is_move(legal) {
                return Ok((legal, next));
            }
        }

        Err(IllegalMoveError)
    }

    fn add_pawn_moves(&self, from: Square, to: Square, moves: &mut Vec<Move>) {
        let is_capture = self.piece_at(to).is_some();
        if to.rank() == 0 || to.rank() == 7 {
            for kind in PromotionPiece::ALL {
                moves.push(Move::new(
                    from,
                    to,
                    if is_capture {
                        MoveKind::PromotionCapture(kind)
                    } else {
                        MoveKind::Promotion(kind)
                    },
                ));
            }
        } else {
            moves.push(Move::new(
                from,
                to,
                if is_capture {
                    MoveKind::Capture
                } else {
                    MoveKind::Normal
                },
            ));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use super::*;
    use crate::test_utils::{
        BACK_RANK, BACK_RANK_GUARDED, CASTLING_BLACK, CASTLING_WHITE, KIWIPETE, PERFT_POSITIONS,
        POSITION_3, board, both_colors, find_move, legal_uci, moves_of, sorted, variant_board,
    };
    use Square as S;

    const KIWIPETE_BLACK: &str =
        "r3k2r/p1ppqpb1/bn2pnp1/3PN3/1p2P3/2N2Q1p/PPPBBPPP/R3K2R b KQkq - 0 1";

    #[test]
    fn pseudo_legal_is_what_gets_generated() {
        let mut positions: Vec<Board> = PERFT_POSITIONS
            .into_iter()
            .chain([KIWIPETE_BLACK, CASTLING_WHITE, CASTLING_BLACK])
            .map(board)
            .collect();
        let next: Vec<Board> = positions
            .iter()
            .flat_map(|position| position.legal_successors().map(|(_, next)| next))
            .collect();
        positions.extend(next);
        // every move that has a kind: the flags 0b0011, 0b0110 and 0b0111 have none
        let all: Vec<Move> = (1..=u16::MAX)
            .filter(|raw| ![0b0011, 0b0110, 0b0111].contains(&(raw >> 12)))
            .map(Move::from_raw)
            .collect();

        for position in positions {
            let generated: HashSet<Move> = position.generate_moves().into_iter().collect();
            for &mv in &all {
                assert_eq!(
                    position.is_pseudo_legal(mv),
                    generated.contains(&mv),
                    "{} {mv:?}",
                    position.to_fen()
                );
            }
        }
    }

    const BISHOP_FROM_D4: [&str; 13] = [
        "a1", "b2", "c3", "e5", "f6", "g7", "h8", "a7", "b6", "c5", "e3", "f2", "g1",
    ];
    const ROOK_FROM_D4: [&str; 14] = [
        "d1", "d2", "d3", "d5", "d6", "d7", "d8", "a4", "b4", "c4", "e4", "f4", "g4", "h4",
    ];

    fn generate(fen: &str) -> (Board, Vec<Move>) {
        let b = board(fen);
        let moves = moves_of(&b);
        (b, moves)
    }

    /// Along every line `depth` plies deep, checks and legality as making each move tells,
    /// with and without a [`CheckInfo`]
    fn assert_checks_and_legality_match(board: &Board, depth: u32) {
        let in_check = board.is_in_check(board.side_to_move());
        let info = board.check_info(in_check);
        for mv in board.generate_moves() {
            let next = board.make_move(mv);
            let fen = board.to_fen();
            let check = next.is_in_check(next.side_to_move());
            assert_eq!(board.gives_check(mv), check, "{mv} gives check in {fen}");
            assert_eq!(
                board.gives_check_with(mv, &info),
                check,
                "{mv} gives check in {fen}, with the info"
            );
            let legal = !next.is_in_check(board.side_to_move());
            assert_eq!(
                board.is_legal(mv, in_check),
                legal,
                "{mv} is legal in {fen}"
            );
            assert_eq!(
                board.is_legal_with(mv, &info),
                legal,
                "{mv} is legal in {fen}, with the info"
            );

            if depth > 1 && legal {
                assert_checks_and_legality_match(&next, depth - 1);
            }
        }
    }

    #[test]
    fn checks_and_legality_without_making_the_move() {
        #[rustfmt::skip]
        let special = [
            "4k3/8/8/8/4N3/8/8/4R1K1 w - - 0 1",      // the knight uncovers the rook
            "7k/8/8/8/8/2P5/1B6/6K1 w - - 0 1",       // the pawn uncovers the bishop
            "4k3/4r3/8/8/8/8/4N3/4K3 w - - 0 1",      // the knight is pinned
            "8/8/8/K2pP2r/8/8/8/7k w - d6 0 1",       // en passant would expose the king
            "6k1/4P3/8/8/8/8/8/4K3 w - - 0 1",        // promotions that check
            "5k2/8/8/8/8/8/8/4K2R w K - 0 1",         // castling that checks
            "4k3/8/8/8/8/8/r7/4K3 w - - 0 1",         // the king along the rook's rank
            "4k3/8/8/8/8/5n2/8/r3K3 w - - 0 1",       // double check: only the king moves
            "4k3/8/8/8/1b6/8/3R4/r3K3 w - - 0 1",     // the pinned rook can't block on d1
            "4k3/8/8/8/8/8/5N2/4K2r w - - 0 1",       // only Nxh1 answers the check
            "k7/8/8/8/8/8/K7/R7 w - - 0 1",           // the king uncovers the rook
            "4k3/8/8/8/1b6/8/3P4/4K3 w - - 0 1",      // the pawn pinned by the bishop
        ];
        for fen in PERFT_POSITIONS
            .into_iter()
            .chain(special)
            .flat_map(both_colors)
        {
            assert_checks_and_legality_match(&board(&fen), 2);
        }
    }

    #[test]
    fn noisy_and_quiet_moves_split_every_move_in_its_order() {
        // the move ordering breaks ties by the order of generation
        for fen in PERFT_POSITIONS.into_iter().chain([KIWIPETE_BLACK]) {
            let position = board(fen);
            let all = position.generate_moves();
            let (quiet, noisy): (Vec<Move>, Vec<Move>) = all.iter().partition(|mv| mv.is_quiet());

            assert_eq!(position.generate_noisy(), noisy, "{fen}");
            assert_eq!(position.generate_quiets(), quiet, "{fen}");
        }
    }

    fn expected(names: &[&str]) -> Vec<String> {
        sorted(names.iter().map(|s| s.to_string()).collect())
    }

    /// The generated moves of `fen` that `keep` accepts, written by `name`
    fn moves_where(
        fen: &str,
        keep: impl Fn(&Move) -> bool,
        name: fn(&Move) -> String,
    ) -> Vec<String> {
        sorted(
            generate(fen)
                .1
                .iter()
                .filter(|mv| keep(mv))
                .map(name)
                .collect(),
        )
    }

    /// The destination of every move starting on each case's square
    fn assert_targets(cases: &[(&str, Square, &[&str])]) {
        for &(fen, from, names) in cases {
            let targets = moves_where(fen, |mv| mv.from() == from, |mv| mv.to().to_algebraic());
            assert_eq!(targets, expected(names), "{fen} from {from}");
        }
    }

    /// Every move starting on each case's square, in UCI, so promotions show the piece
    fn assert_uci_from(cases: &[(&str, Square, &[&str])]) {
        for &(fen, from, names) in cases {
            let moves = moves_where(fen, |mv| mv.from() == from, |mv| mv.to_uci());
            assert_eq!(moves, expected(names), "{fen} from {from}");
        }
    }

    /// The moves of `kind`, in UCI
    fn uci_of_kind(fen: &str, kind: MoveKind) -> Vec<String> {
        moves_where(fen, |mv| mv.kind() == kind, |mv| mv.to_uci())
    }

    /// kind of the generated move written as `uci`
    fn kind_of(fen: &str, uci: &str) -> MoveKind {
        find_move(&board(fen), uci).kind()
    }

    #[test]
    fn knight_moves() {
        #[rustfmt::skip]
        assert_targets(&[
            ("4k3/8/8/8/3N4/8/8/4K3 w - - 0 1", S::D4, &["b3", "b5", "c2", "c6", "e2", "e6", "f3", "f5"]),
            ("4k3/8/8/8/8/8/8/N3K3 w - - 0 1", S::A1, &["b3", "c2"]),
            // own bishop on b3 is skipped, enemy rook on f3 is captured
            ("4k3/8/8/8/3N4/1B3r2/8/4K3 w - - 0 1", S::D4, &["b5", "c2", "c6", "e2", "e6", "f3", "f5"]),
            // only the side to move generates
            ("4k3/8/8/8/3n4/8/8/4K3 b - - 0 1", S::D4, &["b3", "b5", "c2", "c6", "e2", "e6", "f3", "f5"]),
            ("4k3/8/8/8/3N4/8/8/4K3 b - - 0 1", S::D4, &[]),
        ]);
    }

    #[test]
    fn bishop_moves() {
        #[rustfmt::skip]
        assert_targets(&[
            ("4k3/8/8/8/3B4/8/8/4K3 w - - 0 1", S::D4, &BISHOP_FROM_D4),
            // stops before its own knight on c3, captures the enemy knight on f6
            ("4k3/8/5n2/8/3B4/2N5/8/4K3 w - - 0 1", S::D4, &["a7", "b6", "c5", "e3", "e5", "f2", "f6", "g1"]),
        ]);
    }

    #[test]
    fn rook_moves() {
        #[rustfmt::skip]
        assert_targets(&[
            ("4k3/8/8/8/3R4/8/8/4K3 w - - 0 1", S::D4, &ROOK_FROM_D4),
            // stops before its own knight on b4, captures the enemy knight on d7
            ("4k3/3n4/8/8/1N1R4/8/8/4K3 w - - 0 1", S::D4, &["c4", "d1", "d2", "d3", "d5", "d6", "d7", "e4", "f4", "g4", "h4"]),
        ]);
    }

    #[test]
    fn queen_moves_like_bishop_and_rook() {
        let both: Vec<&str> = BISHOP_FROM_D4.into_iter().chain(ROOK_FROM_D4).collect();
        assert_targets(&[("4k3/8/8/8/3Q4/8/8/4K3 w - - 0 1", S::D4, &both)]);
    }

    #[test]
    fn king_moves() {
        #[rustfmt::skip]
        assert_targets(&[
            ("4k3/8/8/8/8/8/8/4K3 w - - 0 1", S::E1, &["d1", "d2", "e2", "f1", "f2"]),
            ("4k3/8/8/8/8/8/8/4K3 b - - 0 1", S::E8, &["d7", "d8", "e7", "f7", "f8"]),
            // own knight on d2 is skipped, the rook on e2 is captured, and f2 is
            // generated even though the rook attacks it: that's the legality filter's job
            ("4k3/8/8/8/8/8/3Nr3/4K3 w - - 0 1", S::E1, &["d1", "e2", "f1", "f2"]),
        ]);
    }

    #[test]
    fn castling() {
        #[rustfmt::skip]
        let cases: [(&str, &[&str]); 17] = [
            ("r3k2r/8/8/8/8/8/8/R3K2R w KQkq - 0 1", &["e1c1", "e1g1"]),
            ("r3k2r/8/8/8/8/8/8/R3K2R b KQkq - 0 1", &["e8c8", "e8g8"]),
            // only the rights still held
            ("r3k2r/8/8/8/8/8/8/R3K2R w Kq - 0 1", &["e1g1"]),
            ("r3k2r/8/8/8/8/8/8/R3K2R b Kq - 0 1", &["e8c8"]),
            ("r3k2r/8/8/8/8/8/8/R3K2R w kq - 0 1", &[]),
            // every square between king and rook must be empty, whatever the color
            ("r3k2r/8/8/8/8/8/8/RN2K2R w KQkq - 0 1", &["e1g1"]),
            ("r3k2r/8/8/8/8/8/8/R3KB1R w KQkq - 0 1", &["e1c1"]),
            ("r3k2r/8/8/8/8/8/8/R3K1nR w KQkq - 0 1", &["e1c1"]),
            ("rn2k2r/8/8/8/8/8/8/R3K2R b KQkq - 0 1", &["e8g8"]),
            // not out of check (bishop on b4)
            ("r3k2r/8/8/8/1b6/8/8/R3K2R w KQkq - 0 1", &[]),
            // not through an attacked square
            ("r3k2r/8/8/8/2b5/8/8/R3K2R w KQkq - 0 1", &["e1c1"]), // f1
            ("r3k2r/8/8/8/8/8/1n6/R3K2R w KQkq - 0 1", &["e1g1"]), // d1
            ("r3k2r/8/8/2B5/8/8/8/R3K2R b KQkq - 0 1", &["e8c8"]), // f8
            // not into an attacked square
            ("r3k2r/8/8/8/3b4/8/8/R3K2R w KQkq - 0 1", &["e1c1"]), // g1
            ("r3k2r/8/8/8/8/1n6/8/R3K2R w KQkq - 0 1", &["e1g1"]), // c1
            // b1 and b8 may be attacked: only the rook crosses them
            ("r3k2r/8/8/8/8/8/b7/R3K2R w KQkq - 0 1", &["e1c1", "e1g1"]),
            ("r3k2r/B7/8/8/8/8/8/R3K2R b KQkq - 0 1", &["e8c8", "e8g8"]),
        ];
        for (fen, names) in cases {
            assert_eq!(uci_of_kind(fen, MoveKind::Castle), expected(names), "{fen}");
        }
    }

    #[test]
    fn pawn_pushes() {
        #[rustfmt::skip]
        assert_uci_from(&[
            ("7k/8/8/8/8/8/4P3/K7 w - - 0 1", S::E2, &["e2e3", "e2e4"]),
            ("7k/8/8/8/8/4P3/8/K7 w - - 0 1", S::E3, &["e3e4"]), // double push only from the start
            ("7k/4p3/8/8/8/8/8/K7 b - - 0 1", S::E7, &["e7e6", "e7e5"]),
            ("7k/8/4p3/8/8/8/8/K7 b - - 0 1", S::E6, &["e6e5"]),
            ("7k/8/8/8/8/8/P7/4K3 w - - 0 1", S::A2, &["a2a3", "a2a4"]),
            ("7k/8/8/8/8/8/7P/K7 w - - 0 1",  S::H2, &["h2h3", "h2h4"]),
            // a piece of either color right in front blocks both pushes
            ("7k/8/8/8/8/4n3/4P3/K7 w - - 0 1", S::E2, &[]),
            ("7k/8/8/8/8/4N3/4P3/K7 w - - 0 1", S::E2, &[]),
            ("7k/4p3/4N3/8/8/8/8/K7 b - - 0 1", S::E7, &[]),
            // two squares ahead it only blocks the double push
            ("7k/8/8/8/4n3/8/4P3/K7 w - - 0 1", S::E2, &["e2e3"]),
            ("7k/4p3/8/4N3/8/8/8/K7 b - - 0 1", S::E7, &["e7e6"]),
        ]);
        let white = "7k/8/8/8/8/8/4P3/K7 w - - 0 1";
        assert_eq!(kind_of(white, "e2e3"), MoveKind::Normal);
        assert_eq!(kind_of(white, "e2e4"), MoveKind::DoublePush);
        assert_eq!(
            kind_of("7k/4p3/8/8/8/8/8/K7 b - - 0 1", "e7e5"),
            MoveKind::DoublePush
        );
    }

    #[test]
    fn pawn_captures() {
        #[rustfmt::skip]
        assert_uci_from(&[
            ("7k/8/8/8/8/3n1n2/4P3/K7 w - - 0 1", S::E2, &["e2d3", "e2e3", "e2e4", "e2f3"]),
            ("7k/4p3/3N1N2/8/8/8/8/K7 b - - 0 1", S::E7, &["e7d6", "e7e5", "e7e6", "e7f6"]),
            // never its own pieces
            ("7k/8/8/8/8/3N1N2/4P3/K7 w - - 0 1", S::E2, &["e2e3", "e2e4"]),
            // only forward
            ("7k/8/8/8/8/8/4P3/K2n1n2 w - - 0 1", S::E2, &["e2e3", "e2e4"]),
            // no wrapping around the edge of the board
            ("7k/8/8/8/8/1n5n/P7/4K3 w - - 0 1", S::A2, &["a2a3", "a2a4", "a2b3"]),
            ("7k/8/8/8/8/n5n1/7P/4K3 w - - 0 1", S::H2, &["h2g3", "h2h3", "h2h4"]),
        ]);
        assert_eq!(
            kind_of("7k/8/8/8/8/3n1n2/4P3/K7 w - - 0 1", "e2d3"),
            MoveKind::Capture
        );
    }

    #[test]
    fn pawn_promotions() {
        #[rustfmt::skip]
        assert_uci_from(&[
            ("7k/4P3/8/8/8/8/8/K7 w - - 0 1", S::E7, &["e7e8q", "e7e8r", "e7e8b", "e7e8n"]),
            // capturing onto the last rank promotes too
            ("3r3k/4P3/8/8/8/8/8/K7 w - - 0 1", S::E7, &[
                "e7e8q", "e7e8r", "e7e8b", "e7e8n",
                "e7d8q", "e7d8r", "e7d8b", "e7d8n",
            ]),
            ("7k/8/8/8/8/8/3p4/K3R3 b - - 0 1", S::D2, &[
                "d2d1q", "d2d1r", "d2d1b", "d2d1n",
                "d2e1q", "d2e1r", "d2e1b", "d2e1n",
            ]),
            // blocked, and nothing to capture
            ("4r2k/4P3/8/8/8/8/8/K7 w - - 0 1", S::E7, &[]),
        ]);
        assert_eq!(
            kind_of("7k/4P3/8/8/8/8/8/K7 w - - 0 1", "e7e8n"),
            MoveKind::Promotion(PromotionPiece::Knight)
        );
    }

    #[test]
    fn en_passant() {
        #[rustfmt::skip]
        let cases: [(&str, &[&str]); 5] = [
            ("7k/8/8/3pP3/8/8/8/K7 w - d6 0 1",  &["e5d6"]),
            ("7k/8/8/2PpP3/8/8/8/K7 w - d6 0 1", &["c5d6", "e5d6"]), // from both sides
            ("7k/8/8/8/3pP3/8/8/K7 b - e3 0 1",  &["d4e3"]),
            ("7k/8/8/3pP3/8/8/8/K7 w - - 0 1",   &[]), // the last move wasn't d7-d5
            ("7k/8/8/3p2P1/8/8/8/K7 w - d6 0 1", &[]), // no pawn beside d5
        ];
        for (fen, names) in cases {
            assert_eq!(
                uci_of_kind(fen, MoveKind::EnPassant),
                expected(names),
                "{fen}"
            );
        }

        // the capturing pawn can still push, and d6 isn't also generated as a normal move
        assert_uci_from(&[("7k/8/8/3pP3/8/8/8/K7 w - d6 0 1", S::E5, &["e5d6", "e5e6"])]);
    }

    /// pseudo-legal: in position 3 b5b6 is pinned and Kb6 is attacked by
    /// c7, so after the legality filter these become perft(1) = 20, 48 and 14
    #[test]
    fn pseudo_legal_move_counts() {
        let cases = [(Board::STARTPOS, 20), (KIWIPETE, 48), (POSITION_3, 16)];
        for (fen, count) in cases {
            assert_eq!(generate(fen).1.len(), count, "{fen}");
        }
    }

    /// pawnless and with nothing to filter, so it's also a known perft(1)
    #[test]
    fn rooks_and_kings_move_count() {
        for fen in [CASTLING_WHITE, CASTLING_BLACK] {
            assert_eq!(generate(fen).1.len(), 26, "{fen}");
        }
    }

    #[test]
    fn moves_go_from_own_pieces_to_other_squares() {
        for fen in PERFT_POSITIONS.into_iter().chain([KIWIPETE_BLACK]) {
            let (b, moves) = generate(fen);
            let us = b.side_to_move();
            for mv in &moves {
                let moved = b.piece_at(mv.from());
                let captured = b.piece_at(mv.to());
                assert_eq!(moved.map(Piece::color), Some(us), "{fen} {mv}");
                assert_ne!(captured.map(Piece::color), Some(us), "{fen} {mv}");
                assert_ne!(
                    captured.map(Piece::kind),
                    Some(PieceKind::King),
                    "{fen} {mv}"
                );
            }
            let distinct: HashSet<Move> = moves.iter().copied().collect();
            assert_eq!(distinct.len(), moves.len(), "{fen}: duplicated moves");
        }
    }

    #[test]
    fn legal_successors_drop_moves_that_leave_the_king_attacked() {
        #[rustfmt::skip]
        let cases: [(&str, &[&str]); 4] = [
            // the knight on e2 is pinned by the rook on e7
            ("4k3/4r3/8/8/8/8/4N3/4K3 w - - 0 1", &["e1d1", "e1d2", "e1f1", "e1f2"]),
            // the king can't step onto the rook's rank
            ("4k3/8/8/8/8/8/7r/4K3 w - - 0 1", &["e1d1", "e1f1"]),
            // in check from a1: f1 is attacked through the square the king leaves,
            // and no rook move blocks or captures
            ("4k3/8/8/8/8/8/8/r3K2R w - - 0 1", &["e1d2", "e1e2", "e1f2"]),
            // bxc6 en passant would take both pawns off the 5th rank and expose
            // the king to the rook; b4 is attacked by the c5 pawn
            ("8/8/8/KPp4r/8/8/8/4k3 w - c6 0 1", &["a5a4", "a5a6", "a5b6", "b5b6"]),
        ];
        for (fen, names) in cases {
            assert_eq!(legal_uci(fen), expected(names), "{fen}");
        }
    }

    /// the flags of every generated move agree with the board it was generated on
    #[test]
    fn move_kinds_match_the_board() {
        // the reference positions and every position one move later, which adds
        // en passant and more promotions to the mix
        let positions: Vec<Board> = PERFT_POSITIONS
            .into_iter()
            .chain([KIWIPETE_BLACK])
            .map(board)
            .flat_map(|b| {
                let next: Vec<Board> = b.legal_successors().map(|(_, next)| next).collect();
                iter::once(b).chain(next)
            })
            .collect();

        for b in &positions {
            for mv in moves_of(b) {
                let (from, to, kind) = (mv.from(), mv.to(), mv.kind());
                let piece = b.piece_at(from).unwrap().kind();
                let is_pawn = piece == PieceKind::Pawn;
                let context = format!("{} {mv} {kind:?}", b.to_fen());

                assert_eq!(
                    mv.is_capture(),
                    b.piece_at(to).is_some() || kind == MoveKind::EnPassant,
                    "{context}"
                );
                assert_eq!(
                    matches!(kind, MoveKind::Promotion(_) | MoveKind::PromotionCapture(_)),
                    is_pawn && (to.rank() == 0 || to.rank() == 7),
                    "{context}"
                );
                assert_eq!(
                    kind == MoveKind::DoublePush,
                    is_pawn && from.rank().abs_diff(to.rank()) == 2,
                    "{context}"
                );
                assert_eq!(
                    kind == MoveKind::EnPassant,
                    is_pawn && Some(to) == b.en_passant(),
                    "{context}"
                );
                assert_eq!(
                    kind == MoveKind::Castle,
                    piece == PieceKind::King && from.file().abs_diff(to.file()) == 2,
                    "{context}"
                );
            }
        }
    }

    fn legal_in_variant(fen: &str) -> Vec<String> {
        let board = variant_board(fen);
        sorted(
            board
                .legal_successors()
                .map(|(mv, _)| mv.to_uci())
                .collect(),
        )
    }

    #[test]
    fn the_king_in_check_may_take_its_own_pieces() {
        for [fen, mirrored] in [BACK_RANK, BACK_RANK_GUARDED].map(both_colors) {
            // mate in standard chess
            assert!(board(&fen).legal_successors().next().is_none(), "{fen}");
            let legal = legal_in_variant(&fen);
            let mirrored_legal = legal_in_variant(&mirrored);
            assert_eq!(legal.len(), mirrored_legal.len(), "{fen}");
            for mv in &legal {
                let mv = find_move(&variant_board(&fen), mv);
                assert_eq!(mv.kind(), MoveKind::Capture, "{fen}");
            }
        }
        assert_eq!(legal_in_variant(BACK_RANK), ["g1f2", "g1g2", "g1h2"]);
        // g2 is guarded once the pawn is gone; gxh3 doesn't stop the rook
        assert_eq!(legal_in_variant(BACK_RANK_GUARDED), ["g1f2", "g1h2"]);
    }

    #[test]
    fn only_in_check_and_only_the_king() {
        // not in check: the king stays where it is
        assert!(
            legal_in_variant("6k1/8/8/8/8/8/5PPP/6K1 w - - 0 1")
                .iter()
                .all(|mv| !["g1f2", "g1g2", "g1h2"].contains(&mv.as_str()))
        );
        // in check, the rook on a2 still may not take its own pawn
        let board = variant_board("6k1/8/8/8/8/8/R4PPP/r5K1 w - - 0 1");
        assert!(board.is_in_check(Color::White));
        for mv in board.generate_moves() {
            if board
                .piece_at(mv.to())
                .is_some_and(|p| p.color() == Color::White)
            {
                assert_eq!(mv.from(), S::G1, "{mv}");
            }
        }
    }

    #[test]
    fn the_variant_only_adds_the_kings_captures_in_check() {
        for fen in PERFT_POSITIONS.into_iter().flat_map(both_colors) {
            let standard = board(&fen);
            let variant = variant_board(&fen);
            let us = standard.side_to_move();
            let extra: Vec<Move> = variant
                .generate_moves()
                .into_iter()
                .filter(|mv| !standard.generate_moves().contains(mv))
                .collect();
            assert!(
                standard
                    .generate_moves()
                    .iter()
                    .all(|mv| variant.generate_moves().contains(mv)),
                "{fen}"
            );
            assert_eq!(extra.is_empty(), !standard.is_in_check(us), "{fen}");
            for mv in extra {
                assert_eq!(mv.from(), standard.king(us), "{fen}");
                assert_eq!(standard.piece_at(mv.to()).unwrap().color(), us, "{fen}");
            }
        }
    }

    /// Positions of the variant where the king is in check next to its own pieces, and
    /// the ones a move after
    fn variant_positions() -> Vec<Board> {
        let fens = [
            BACK_RANK,
            BACK_RANK_GUARDED,
            // the queen checks from e7, the king is boxed in by its own pieces
            "r1bqkbnr/ppppQppp/2n5/8/8/8/PPPP1PPP/RNB1KBNR b KQkq - 0 1",
            KIWIPETE,
            // the queen the king takes on e1 would otherwise check through f1
            "5r2/8/8/8/8/k7/8/4QK2 w - - 0 1",
            "3r4/3k4/p7/b1p1BB2/bp6/1q6/3K1nPP/4R2R b - - 3 20",
        ];
        let mut positions: Vec<Board> = fens
            .into_iter()
            .flat_map(both_colors)
            .map(|fen| variant_board(&fen))
            .collect();
        let next: Vec<Board> = positions
            .iter()
            .flat_map(|position| position.legal_successors().map(|(_, next)| next))
            .collect();
        positions.extend(next);
        positions
    }

    #[test]
    fn pseudo_legal_is_what_gets_generated_in_the_variant() {
        let all: Vec<Move> = (1..=u16::MAX)
            .filter(|raw| ![0b0011, 0b0110, 0b0111].contains(&(raw >> 12)))
            .map(Move::from_raw)
            .collect();
        let positions = variant_positions();
        assert!(positions.iter().any(|p| p.is_in_check(p.side_to_move())));
        for position in positions {
            let generated: HashSet<Move> = position.generate_moves().into_iter().collect();
            for &mv in &all {
                assert_eq!(
                    position.is_pseudo_legal(mv),
                    generated.contains(&mv),
                    "{} {mv:?}",
                    position.to_fen()
                );
            }
        }
    }

    #[test]
    fn noisy_and_quiets_split_the_moves_of_the_variant() {
        for position in variant_positions() {
            let mut split = position.generate_noisy();
            split.extend(position.generate_quiets());
            assert_eq!(
                sorted(split.iter().map(|mv| mv.to_uci()).collect()),
                sorted(
                    position
                        .generate_moves()
                        .iter()
                        .map(|mv| mv.to_uci())
                        .collect()
                ),
                "{}",
                position.to_fen()
            );
        }
    }

    #[test]
    fn checks_and_legality_without_making_the_move_in_the_variant() {
        for position in variant_positions() {
            assert_checks_and_legality_match(&position, 2);
        }
    }
}
