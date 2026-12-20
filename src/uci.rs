use std::{
    fmt,
    io::{self, Write},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use crate::{
    bench::{self, BENCH, BenchError, SEARCH_BENCH, SEARCH_BENCH_DEPTH},
    board::{Board, FenParseError, movegen::IllegalMoveError},
    book::{Book, BookError},
    chess_move::{AbstractMove, Move, MoveParseError},
    eval::{EvalNoise, NETWORK_NAME},
    piece::Color,
    rng::Rng,
    search::{Budget, Limits, MoveOrdering, Ponder, Searcher, TranspositionTable, Variety},
    zobrist::ZobristHash,
};

#[derive(Debug)]
pub enum UciError {
    EmptyInput,
    UnknownCommand(String),
    UnexpectedArgs(String),
    FenError(FenParseError),
    MoveParseError(String),
    IllegalMove(String),
    Bench(BenchError),
    Book(String, BookError),
    Io(io::Error),
    SearchPanicked,
}

impl fmt::Display for UciError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::EmptyInput => write!(f, "empty input"),
            Self::UnknownCommand(command) => write!(f, "unknown command {command}"),
            Self::UnexpectedArgs(message) => write!(f, "{message}"),
            Self::FenError(e) => write!(f, "invalid FEN: {e:?}"),
            Self::MoveParseError(mv) => write!(f, "can't read the move {mv}"),
            Self::IllegalMove(mv) => write!(f, "illegal move {mv}"),
            Self::Bench(e) => write!(f, "bench: {e:?}"),
            Self::Book(path, e) => write!(f, "no book from {path}: {e}"),
            Self::Io(e) => write!(f, "{e}"),
            Self::SearchPanicked => write!(f, "the search panicked"),
        }
    }
}

impl From<io::Error> for UciError {
    fn from(e: io::Error) -> Self {
        UciError::Io(e)
    }
}

impl From<BenchError> for UciError {
    fn from(e: BenchError) -> Self {
        UciError::Bench(e)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Control {
    Continue,
    Quit,
}

/// The size of the table, unless the `Hash` option says otherwise
const HASH_MB: usize = 64;
const MAX_HASH_MB: usize = 65_536;
const MAX_EVAL_NOISE: i16 = 50;
const MAX_VARIETY: i16 = 1200;

/// The standard output, a line at a time: `write_fmt` locks it once for the whole line,
/// so the lines of the search thread and of the main one never get mixed
#[derive(Debug, Clone, Copy, Default)]
pub struct Stdout;

impl Write for Stdout {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        io::stdout().write(buf)
    }

    fn write_fmt(&mut self, args: fmt::Arguments) -> io::Result<()> {
        io::stdout().write_fmt(args)
    }

    fn flush(&mut self) -> io::Result<()> {
        io::stdout().flush()
    }
}

/// What a search learns and the next one starts from.
type SearchMemory = (TranspositionTable, MoveOrdering);

/// What the search thread gives back when it ends.
type SearchResult = (SearchMemory, io::Result<()>);

/// The engine's side of the protocol.
pub struct Uci<W> {
    board: Board,
    /// The positions of the game before `board`, oldest first, for repetitions.
    history: Vec<ZobristHash>,
    /// The table and the ordering, here whenever no search has them
    search_memory: Option<SearchMemory>,
    /// The size of the table in MB, from the `Hash` option
    hash_mb: usize,
    /// The search running, which gives them back once it ends
    search: Option<JoinHandle<SearchResult>>,
    /// The search running is a `go infinite`, which only ends with `stop`
    infinite: bool,
    /// Set by `stop` and `quit` to end the search early
    stop: Arc<AtomicBool>,
    /// The clock of a `go ponder`, which `ponderhit` starts
    ponder: Arc<Ponder>,
    /// When the search running got its `go`
    search_start: Instant,
    /// The `EvalNoise` option, in centipawns, and the seed of this game
    eval_noise: EvalNoise,
    /// The `Variety` option, in centipawns: 0 plays the best move
    variety: i16,
    /// The engine's own book, or the one of the `BookFile` option. None if that one
    /// didn't open.
    book: Option<Book>,
    /// The `OwnBook` option: whether the book plays the moves it has
    own_book: bool,
    /// The `KingSelfCapture` option: the variant where the king in check may take a
    /// piece of its own
    king_self_capture: bool,
    book_rng: Rng,
    out: W,
    debug: bool,
}

impl Default for Uci<Stdout> {
    fn default() -> Self {
        Self::new(Stdout)
    }
}

impl<W: Write + Clone + Send + 'static> Uci<W> {
    pub fn new(out: W) -> Self {
        let mut uci = Self {
            board: Board::startpos(),
            history: Vec::new(),
            search_memory: Some((TranspositionTable::new(HASH_MB), MoveOrdering::new())),
            hash_mb: HASH_MB,
            search: None,
            infinite: false,
            stop: Arc::new(AtomicBool::new(false)),
            ponder: Arc::new(Ponder::default()),
            search_start: Instant::now(),
            eval_noise: EvalNoise {
                seed: 0,
                amplitude: 0,
            },
            variety: 0,
            book: Some(Book::builtin()),
            own_book: false,
            king_self_capture: false,
            book_rng: Rng::with_time_seed(),
            out,
            debug: false,
        };
        uci.eval_noise.seed = uci.book_rng.next_u64();
        uci
    }

    #[cfg(test)]
    pub(crate) fn board(&self) -> &Board {
        &self.board
    }

    pub fn report(&mut self, error: &UciError) -> io::Result<()> {
        // some GUIs send empty lines
        if matches!(error, UciError::EmptyInput) {
            return Ok(());
        }
        writeln!(self.out, "info string ignored, {error}")?;
        self.out.flush()
    }

    /// Runs `line`. A `go` that searches returns right away, and the search writes its
    /// `bestmove` from its own thread.
    pub fn handle(&mut self, line: &str) -> Result<Control, UciError> {
        let mut tokens = line.split_whitespace();
        let command = tokens.next().ok_or(UciError::EmptyInput)?;

        match command {
            "uci" => {
                writeln!(
                    self.out,
                    "id name runner-chess {}",
                    env!("CARGO_PKG_VERSION")
                )?;
                writeln!(self.out, "id author Rafael Nunes Santana")?;
                writeln!(
                    self.out,
                    "option name Hash type spin default {HASH_MB} min 1 max {MAX_HASH_MB}"
                )?;
                writeln!(self.out, "option name OwnBook type check default false")?;
                writeln!(
                    self.out,
                    "option name Variety type spin default 0 min 0 max {MAX_VARIETY}"
                )?;
                writeln!(self.out, "option name BookFile type string default <empty>")?;
                // the GUI decides whether to ponder, the engine only has to follow
                writeln!(self.out, "option name Ponder type check default false")?;
                writeln!(
                    self.out,
                    "option name EvalNoise type spin default 0 min 0 max {MAX_EVAL_NOISE}"
                )?;
                writeln!(
                    self.out,
                    "option name KingSelfCapture type check default false"
                )?;
                writeln!(self.out, "info string {NETWORK_NAME}")?;
                writeln!(self.out, "uciok")?;
            }
            // even while searching, without waiting for it
            "isready" => writeln!(self.out, "readyok")?,
            "debug" => match tokens.next() {
                Some("on") => self.debug = true,
                Some("off") => self.debug = false,
                Some(other) => {
                    return Err(UciError::UnexpectedArgs(format!(
                        "unexpected debug option: {other}"
                    )));
                }
                None => {
                    return Err(UciError::UnexpectedArgs(
                        "usage: debug [on | off]".to_string(),
                    ));
                }
            },
            "ucinewgame" => {
                self.wait_search()?;
                self.board = Board::startpos().with_king_self_capture(self.king_self_capture);
                self.history.clear();

                let (tt, ordering) = self.search_memory_mut();
                tt.clear();
                ordering.clear();
                // another game, other noise
                self.eval_noise.seed = self.book_rng.next_u64();
            }
            "position" => {
                let args: Vec<&str> = tokens.collect();
                self.set_position(&args)?;
            }
            "go" => {
                // the GUI's clock started when it sent `go`
                let start = Instant::now();
                let args: Vec<&str> = tokens.collect();
                // the GUI shouldn't send `go` while searching, but the table and the
                // ordering can't be in two searches at once
                self.wait_search()?;
                match args.as_slice() {
                    ["perft", depth] => self.go_perft(depth)?,
                    ["perft", ..] => {
                        return Err(UciError::UnexpectedArgs(
                            "usage: go perft <depth>".to_string(),
                        ));
                    }
                    _ => self.go_search(&args, start)?,
                }
            }
            "stop" => self.stop_search()?,
            "ponderhit" => self.ponder_hit(),
            "setoption" => {
                let args: Vec<&str> = tokens.collect();
                self.set_option(&args)?;
            }
            "d" => {
                let us = self.board.side_to_move();
                let checkers = self.board.attackers_by(self.board.king(us), us.oposite());
                let checkers: Vec<String> = checkers.map(|sq| sq.to_string()).collect();
                writeln!(
                    self.out,
                    "\n{}\nFen: {}\nCheckers: {}\n",
                    self.board,
                    self.board.to_fen(),
                    checkers.join(" ")
                )?;
            }
            "bench" => {
                let args: Vec<&str> = tokens.collect();
                // a search at the same time would take half the CPU and mix its output
                self.wait_search()?;
                run_bench(&args, &mut self.out)?;
            }
            "quit" => {
                // what the search found doesn't matter anymore, only that it ends
                let _ = self.stop_search();
                return Ok(Control::Quit);
            }
            _ => return Err(UciError::UnknownCommand(command.to_string())),
        }

        self.out.flush()?;
        Ok(Control::Continue)
    }

    /// `position startpos [moves ...]` or `position fen <6 fields> [moves ...]`. The
    /// game comes in full every time, so the history starts over. On an error, the
    /// position stays as it was.
    fn set_position(&mut self, args: &[&str]) -> Result<(), UciError> {
        let moves_idx = args.iter().position(|&t| t == "moves");
        let (setup, moves) = match moves_idx {
            Some(i) => (&args[..i], &args[i + 1..]),
            None => (args, &[][..]),
        };

        let board = match setup {
            ["startpos"] => Board::startpos(),
            ["fen", fen @ ..] if !fen.is_empty() => {
                Board::from_fen(&fen.join(" ")).map_err(UciError::FenError)?
            }
            _ => {
                return Err(UciError::UnexpectedArgs(format!(
                    "invalid position args: {}",
                    args.join(" ")
                )));
            }
        };

        let mut board = board.with_king_self_capture(self.king_self_capture);
        // nothing to clear after a capture or a pawn move: the search doesn't look
        // further back than the halfmove clock
        let mut history = Vec::with_capacity(moves.len());
        for &uci in moves {
            let mv = AbstractMove::from_uci(uci)
                .map_err(|MoveParseError| UciError::MoveParseError(uci.to_string()))?;
            let (_, next) = board
                .resolve_move(mv)
                .map_err(|IllegalMoveError| UciError::IllegalMove(uci.to_string()))?;
            history.push(board.hash());
            board = next;
        }

        self.board = board;
        self.history = history;
        Ok(())
    }

    /// `setoption name <name> [value <value>]`. Names don't depend on case, and the
    /// options the engine doesn't have get ignored.
    fn set_option(&mut self, args: &[&str]) -> Result<(), UciError> {
        let ["name", rest @ ..] = args else {
            return Err(UciError::UnexpectedArgs(
                "usage: setoption name <name> [value <value>]".to_string(),
            ));
        };
        let (name, value) = match rest.iter().position(|&token| token == "value") {
            Some(i) => (&rest[..i], Some(rest[i + 1..].join(" "))),
            None => (rest, None),
        };

        match name.join(" ").to_ascii_lowercase().as_str() {
            "ownbook" => {
                self.own_book = match value.as_deref().map(str::to_ascii_lowercase).as_deref() {
                    Some("true") => true,
                    Some("false") => false,
                    _ => {
                        return Err(UciError::UnexpectedArgs(
                            "OwnBook is true or false".to_string(),
                        ));
                    }
                };
            }
            "kingselfcapture" => {
                self.king_self_capture =
                    match value.as_deref().map(str::to_ascii_lowercase).as_deref() {
                        Some("true") => true,
                        Some("false") => false,
                        _ => {
                            return Err(UciError::UnexpectedArgs(
                                "KingSelfCapture is true or false".to_string(),
                            ));
                        }
                    };
                self.wait_search()?;
                self.board = self
                    .board
                    .clone()
                    .with_king_self_capture(self.king_self_capture);
            }
            "bookfile" => {
                // a book that doesn't open leaves none, rather than the one before
                self.book = None;
                let path = value.unwrap_or_default();
                // back to the engine's own
                if path.is_empty() || path == "<empty>" {
                    self.book = Some(Book::builtin());
                    return Ok(());
                }
                let book = Book::open(&path).map_err(|e| UciError::Book(path.clone(), e))?;
                writeln!(self.out, "info string book {path}, {} entries", book.len())?;
                self.book = Some(book);
            }
            "evalnoise" => {
                self.eval_noise.amplitude = value
                    .and_then(|value| value.parse::<i16>().ok())
                    .filter(|noise| (0..=MAX_EVAL_NOISE).contains(noise))
                    .ok_or_else(|| {
                        UciError::UnexpectedArgs(format!(
                            "EvalNoise goes from 0 to {MAX_EVAL_NOISE}"
                        ))
                    })?;
            }
            "hash" => {
                let megabytes = value
                    .and_then(|value| value.parse::<usize>().ok())
                    .filter(|megabytes| (1..=MAX_HASH_MB).contains(megabytes))
                    .ok_or_else(|| {
                        UciError::UnexpectedArgs(format!("Hash goes from 1 to {MAX_HASH_MB} MB"))
                    })?;

                self.wait_search()?;
                self.hash_mb = megabytes;
                let (tt, ordering) = self
                    .search_memory
                    .take()
                    .expect("the values are back whenever no search is running");
                // the old table goes first, so that both never take the memory at once
                drop(tt);
                self.search_memory = Some((TranspositionTable::new(megabytes), ordering));
            }
            "variety" => {
                self.variety = value
                    .and_then(|value| value.parse::<i16>().ok())
                    .filter(|variety| (0..=MAX_VARIETY).contains(variety))
                    .ok_or_else(|| {
                        UciError::UnexpectedArgs(format!("Variety goes from 0 to {MAX_VARIETY}"))
                    })?;
            }
            _ => (),
        };

        Ok(())
    }

    /// `go perft <depth>`: the divide of the current position, in Stockfish's format
    fn go_perft(&mut self, depth: &str) -> Result<(), UciError> {
        let depth =
            depth
                .parse::<u32>()
                .ok()
                .filter(|&d| d > 0)
                .ok_or(UciError::UnexpectedArgs(
                    "go perft depth is not a positive number".to_string(),
                ))?;

        let start = Instant::now();
        let divide = self.board.divide(depth);
        let elapsed = start.elapsed();
        let total: u64 = divide.iter().map(|&(_, count)| count).sum();

        for (mv, count) in divide {
            writeln!(self.out, "{mv}: {count}")?;
        }
        if self.debug {
            writeln!(
                self.out,
                "info time {} nodes {total} nps {}",
                elapsed.as_millis(),
                bench::nps(total, elapsed)
            )?;
        }
        writeln!(self.out, "Nodes searched: {total}")?;
        Ok(())
    }

    /// `go [wtime <ms>] [btime <ms>] [winc <ms>] [binc <ms>] [movestogo <n>] [depth <n>]
    /// [movetime <ms>] [nodes <n>] [infinite] [ponder]`: plays the book's move if it has
    /// one, or else starts a search in its own thread. A `go ponder` searches
    /// the position after the move it expects the opponent to play, its clock held until
    /// `ponderhit`, and writes no `bestmove` before that or `stop`
    fn go_search(&mut self, args: &[&str], start: Instant) -> Result<(), UciError> {
        let limits = parse_go(args)?;
        if let Some(mv) = self.book_move(&limits) {
            writeln!(self.out, "info string book move {mv}")?;
            writeln!(self.out, "bestmove {mv}")?;
            return Ok(());
        }

        let budget = Budget::new(&limits, self.board.side_to_move(), start);

        let (board, history) = (self.board.clone(), self.history.clone());
        let mut memory = self
            .search_memory
            .take()
            .expect("no search is running, so the values are here");
        let infinite = limits.infinite;
        let stop = Arc::clone(&self.stop);
        let ponder = limits.ponder.then(|| Arc::clone(&self.ponder));
        let noise = self.eval_noise;
        let variety = (self.variety > 0).then(|| Variety {
            margin: self.variety,
            rng: Rng(self.book_rng.next_u64()),
        });
        let mut out = self.out.clone();

        // before the thread starts, so that a `stop` or a `ponderhit` right after can't get
        // lost
        stop.store(false, Ordering::Relaxed);
        if let Some(ponder) = &ponder {
            ponder.start();
        }
        self.search_start = start;
        self.search = Some(thread::spawn(move || {
            let search = Search {
                board: &board,
                history: &history,
                stop: &stop,
                infinite,
                ponder: ponder.as_deref(),
                noise,
                variety,
            };
            let result = search.run(budget, &mut memory, &mut out);
            (memory, result)
        }));
        self.infinite = infinite;
        Ok(())
    }

    /// The opponent played the move the search was pondering on: from now on, it plays on
    /// its own clock
    fn ponder_hit(&mut self) {
        if let Some(search) = &self.search
            && self.ponder.is_pondering()
        {
            self.ponder.hit(self.search_start.elapsed());
            // in case it already finished and waits for this to write its `bestmove`
            search.thread().unpark();
        }
    }

    fn book_move(&mut self, limits: &Limits) -> Option<Move> {
        // an analysis (infinite) wants the search's opinion, not the book's, and a
        // `bestmove` while pondering would get played
        if self.own_book && !limits.infinite && !limits.ponder {
            self.book
                .as_ref()
                .and_then(|book| book.pick(&self.board, &mut self.book_rng))
        } else {
            None
        }
    }

    /// Asks the search to end, if one is running, and waits for its `bestmove`
    fn stop_search(&mut self) -> Result<(), UciError> {
        self.stop.store(true, Ordering::Relaxed);
        self.wait_search()
    }

    /// Waits for the search, if one is running, and takes the table and the ordering back
    fn wait_search(&mut self) -> Result<(), UciError> {
        let Some(search) = self.search.take() else {
            return Ok(());
        };
        // the GUI should have sent `stop`, but an infinite search would never end, nor a
        // pondering one
        if self.infinite || self.ponder.is_pondering() {
            self.stop.store(true, Ordering::Relaxed);
        }
        // in case it already finished and waits for `stop` to write its `bestmove`
        search.thread().unpark();
        let joined = search.join();
        // a pondering search that `stop` ended leaves no ponder behind
        self.ponder.end();
        match joined {
            Ok((values, result)) => {
                self.search_memory = Some(values);
                result.map_err(UciError::Io)
            }
            // the table and the ordering went down with the thread: start over with new
            // ones
            Err(_) => {
                self.search_memory =
                    Some((TranspositionTable::new(self.hash_mb), MoveOrdering::new()));
                Err(UciError::SearchPanicked)
            }
        }
    }

    fn search_memory_mut(&mut self) -> &mut SearchMemory {
        self.search_memory
            .as_mut()
            .expect("the values are back whenever no search is running")
    }
}

/// What the search thread of a `go` gets
struct Search<'a> {
    board: &'a Board,
    history: &'a [ZobristHash],
    stop: &'a AtomicBool,
    infinite: bool,
    ponder: Option<&'a Ponder>,
    noise: EvalNoise,
    variety: Option<Variety>,
}

impl Search<'_> {
    /// The search and its `bestmove`, which only gets written if every `info` could be.
    /// After an `infinite` one, only once `stop` comes, even if the search ended before,
    /// and after a pondering one, once `stop` or `ponderhit` comes.
    fn run(
        self,
        budget: Budget,
        (tt, ordering): &mut SearchMemory,
        out: &mut impl Write,
    ) -> io::Result<()> {
        let mut searcher = Searcher::new(budget, tt, ordering).stopped_by(self.stop);
        if let Some(ponder) = self.ponder {
            searcher = searcher.pondering(ponder);
        }
        if self.noise.amplitude > 0 {
            searcher = searcher.with_eval_noise(self.noise);
        }
        if let Some(variety) = self.variety {
            searcher = searcher.with_variety(variety);
        }
        let best = searcher.search_root(self.board, self.history, out)?;

        // `wait_search` and `ponder_hit` unpark this thread
        while (self.infinite || self.ponder.is_some_and(Ponder::is_pondering))
            && !self.stop.load(Ordering::Relaxed)
        {
            thread::park();
        }
        match best {
            Some(mv) => match ponder_move(self.board, mv, tt) {
                Some(reply) => writeln!(out, "bestmove {mv} ponder {reply}")?,
                None => writeln!(out, "bestmove {mv}")?,
            },
            None => writeln!(out, "bestmove 0000")?,
        }
        out.flush()
    }
}

/// The move the engine wants to ponder on. For now we only look at the tt
fn ponder_move(board: &Board, best: Move, tt: &TranspositionTable) -> Option<Move> {
    let after = board.make_legal_move(best)?;
    let reply = tt.probe(after.hash())?.best_move?;
    after
        .legal_successors()
        .any(|(mv, _)| mv == reply)
        .then_some(reply)
}

/// `bench` runs perft on fixed positions, `bench search [depth]` searches them.
fn run_bench(args: &[&str], out: &mut impl Write) -> Result<(), UciError> {
    match args {
        [] => bench::run(&BENCH, out)?,
        ["search"] => bench::run_search(&SEARCH_BENCH, SEARCH_BENCH_DEPTH, out)?,
        ["search", depth] => {
            let depth =
                depth
                    .parse::<u32>()
                    .ok()
                    .filter(|&d| d > 0)
                    .ok_or(UciError::UnexpectedArgs(
                        "bench search depth is not a positive number".to_string(),
                    ))?;
            bench::run_search(&SEARCH_BENCH, depth, out)?
        }
        _ => {
            return Err(UciError::UnexpectedArgs(
                "usage: bench [search [depth]]".to_string(),
            ));
        }
    }
    Ok(())
}

/// Parses the arguments of a searching `go`. Anything not supported yet (`searchmoves`,
/// `mate`) is ignored, so the GUI still gets a move.
fn parse_go(args: &[&str]) -> Result<Limits, UciError> {
    let mut limits = Limits::default();
    let mut args = args.iter();

    while let Some(&name) = args.next() {
        let mut number = || {
            args.next()
                .and_then(|value| value.parse::<i64>().ok())
                .ok_or_else(|| UciError::UnexpectedArgs(format!("go {name} expects a number")))
        };
        // some GUIs send negative times once the clock runs out
        let millis = |ms: i64| Duration::from_millis(ms.max(0) as u64);
        let count = |n: i64| n.clamp(1, u32::MAX.into()) as u32;

        match name {
            "depth" => limits.depth = Some(count(number()?)),
            "movestogo" => limits.movestogo = Some(count(number()?)),
            "movetime" => limits.movetime = Some(millis(number()?)),
            "wtime" => limits.time[Color::White] = Some(millis(number()?)),
            "btime" => limits.time[Color::Black] = Some(millis(number()?)),
            "winc" => limits.inc[Color::White] = millis(number()?),
            "binc" => limits.inc[Color::Black] = millis(number()?),
            "nodes" => limits.nodes = Some(number()?.max(1) as u64),
            "infinite" => limits.infinite = true,
            "ponder" => limits.ponder = true,
            _ => (),
        }
    }

    Ok(limits)
}

#[cfg(test)]
mod tests {
    use std::{assert_matches, sync::Mutex};

    use super::*;
    use crate::test_utils::{CASTLING_WHITE, KIWIPETE, LOST_KING, MATED};

    /// An output the tests can read, shared with the search thread
    #[derive(Clone, Default)]
    struct SharedBuffer(Arc<Mutex<Vec<u8>>>);

    impl SharedBuffer {
        /// Everything written since the last time
        fn take(&self) -> String {
            String::from_utf8(std::mem::take(&mut *self.0.lock().unwrap())).unwrap()
        }
    }

    impl Write for SharedBuffer {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        // a line at a time, as Stdout
        fn write_fmt(&mut self, args: fmt::Arguments) -> io::Result<()> {
            self.0.lock().unwrap().write_fmt(args)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Without a book, so that the start position gets searched
    fn uci() -> Uci<SharedBuffer> {
        let mut uci = Uci::new(SharedBuffer::default());
        uci.book = None;
        uci
    }

    /// Runs `line` and, if it started a search, waits for it. Returns what got written
    /// since the last time.
    fn run(uci: &mut Uci<SharedBuffer>, line: &str) -> Result<(Control, String), UciError> {
        let control = uci.handle(line)?;
        uci.wait_search()?;
        Ok((control, uci.out.take()))
    }

    fn fen_after(line: &str) -> String {
        let mut uci = uci();
        run(&mut uci, line).unwrap();
        uci.board().to_fen()
    }

    #[test]
    fn handshake() {
        let mut uci = uci();

        let (control, out) = run(&mut uci, "uci").unwrap();
        assert_eq!(control, Control::Continue);
        let version = env!("CARGO_PKG_VERSION");
        assert!(
            out.starts_with(&format!("id name runner-chess {version}\n")),
            "{out}"
        );
        assert!(
            out.contains("option name Hash type spin default 64 min 1 max 65536\n"),
            "{out}"
        );
        assert!(
            out.contains("option name Ponder type check default false\n"),
            "{out}"
        );
        assert!(
            out.contains("option name EvalNoise type spin default 0 min 0 max 50\n"),
            "{out}"
        );
        assert!(
            out.contains("option name Variety type spin default 0 min 0 max 1200\n"),
            "{out}"
        );
        // which network plays, as GUIs show the info strings to the user
        assert!(
            out.ends_with(&format!("info string {NETWORK_NAME}\nuciok\n")),
            "{out}"
        );

        let (_, out) = run(&mut uci, "isready").unwrap();
        assert_eq!(out, "readyok\n");
    }

    #[test]
    fn quit() {
        let mut uci = uci();
        assert_eq!(run(&mut uci, "quit").unwrap().0, Control::Quit);
    }

    #[test]
    fn empty_and_unknown_commands() {
        let mut uci = uci();
        assert!(matches!(run(&mut uci, "   "), Err(UciError::EmptyInput)));
        assert!(matches!(
            run(&mut uci, "foo"),
            Err(UciError::UnknownCommand(_))
        ));
    }

    #[test]
    fn position_startpos() {
        assert_eq!(fen_after("position startpos"), Board::startpos().to_fen());
    }

    #[test]
    fn position_startpos_with_moves() {
        assert_eq!(
            fen_after("position startpos moves e2e4 e7e5 g1f3"),
            "rnbqkbnr/pppp1ppp/8/4p3/4P3/5N2/PPPP1PPP/RNBQKB1R b KQkq - 1 2"
        );
    }

    #[test]
    fn position_fen() {
        assert_eq!(
            fen_after(&format!("position fen {CASTLING_WHITE}")),
            CASTLING_WHITE
        );
    }

    #[test]
    fn position_fen_with_moves() {
        assert_eq!(
            fen_after(&format!("position fen {CASTLING_WHITE} moves e1g1 e8c8")),
            "2kr3r/8/8/8/8/8/8/R4RK1 w - - 2 2"
        );
    }

    #[test]
    fn position_with_promotion() {
        assert_eq!(
            fen_after("position fen 8/P7/8/8/8/8/8/k6K w - - 0 1 moves a7a8n"),
            "N7/8/8/8/8/8/8/k6K b - - 0 1"
        );
    }

    #[test]
    fn position_fen_without_the_clocks() {
        // as En Croissant sends the positions of its books
        assert_eq!(
            fen_after(
                "position fen rnbqk1nr/pp2bppp/4p3/2pp4/8/5NP1/PPPPPPBP/RNBQ1RK1 w kq - \
                 moves e2e4 d5e4"
            ),
            "rnbqk1nr/pp2bppp/4p3/2p5/4p3/5NP1/PPPP1PBP/RNBQ1RK1 w kq - 0 2"
        );
    }

    #[test]
    fn position_with_an_uppercase_promotion() {
        assert_eq!(
            fen_after("position fen 8/P7/8/8/8/8/8/k6K w - - 0 1 moves a7a8N"),
            "N7/8/8/8/8/8/8/k6K b - - 0 1"
        );
    }

    #[test]
    fn errors_get_reported_to_the_gui() {
        let mut uci = uci();
        let error = run(&mut uci, "position fen nonsense").unwrap_err();
        uci.report(&error).unwrap();
        let out = uci.out.take();
        assert!(out.starts_with("info string ignored, invalid FEN"), "{out}");
        assert_eq!(uci.board().to_fen(), Board::startpos().to_fen());

        let error = run(&mut uci, "position startpos moves e2e5").unwrap_err();
        uci.report(&error).unwrap();
        assert_eq!(uci.out.take(), "info string ignored, illegal move e2e5\n");

        // not worth a line in the GUI's log
        let error = run(&mut uci, "   ").unwrap_err();
        uci.report(&error).unwrap();
        assert_eq!(uci.out.take(), "");
    }

    #[test]
    fn position_persists_between_commands() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        run(&mut uci, "isready").unwrap();
        assert_eq!(
            uci.board().to_fen(),
            "rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1"
        );
    }

    #[test]
    fn ucinewgame_resets_board() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        run(&mut uci, "ucinewgame").unwrap();
        assert_eq!(uci.board().to_fen(), Board::startpos().to_fen());
        assert!(uci.history.is_empty());
    }

    #[test]
    fn position_invalid_args() {
        let mut uci = uci();
        for line in [
            "position",
            "position foo",
            "position fen",
            "position startpos e2e4",
        ] {
            assert!(
                matches!(run(&mut uci, line), Err(UciError::UnexpectedArgs(_))),
                "{line}"
            );
        }
        assert!(matches!(
            run(&mut uci, "position fen not/a/fen w - - 0 1"),
            Err(UciError::FenError(_))
        ));
    }

    #[test]
    fn position_bad_move_does_not_change_board() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        let before = uci.board().to_fen();
        let history = uci.history.clone();

        assert!(matches!(
            run(&mut uci, "position startpos moves e2e4 e7e5 xx"),
            Err(UciError::MoveParseError(_))
        ));
        assert!(matches!(
            run(&mut uci, "position startpos moves e2e4 e2e4"),
            Err(UciError::IllegalMove(_))
        ));
        assert_eq!(uci.board().to_fen(), before);
        assert_eq!(uci.history, history);
    }

    #[test]
    fn position_keeps_the_game_for_repetitions() {
        let mut uci = uci();
        // back to the start: the current position is also the first of the history
        run(&mut uci, "position startpos moves g1f3 g8f6 f3g1 f6g8").unwrap();
        assert_eq!(uci.history.len(), 4);
        assert_eq!(uci.history[0], uci.board().hash());

        // the position right after a pawn move can still come back
        run(&mut uci, "position startpos moves e2e4 g8f6 g1f3 f6g8 f3g1").unwrap();
        assert!(uci.history.contains(&uci.board().hash()));

        // the GUI sends the whole game every time, so the history starts over
        run(&mut uci, "position startpos moves e2e4").unwrap();
        assert_eq!(uci.history, [Board::startpos().hash()]);
    }

    /// The move of the `bestmove` line, which must come last.
    fn bestmove(out: &str) -> &str {
        let last = out.lines().last().unwrap_or_default();
        let rest = last
            .strip_prefix("bestmove ")
            .unwrap_or_else(|| panic!("no bestmove at the end of {out}"));
        rest.split_whitespace().next().unwrap_or_default()
    }

    #[test]
    fn go_outputs_legal_bestmove() {
        let mut uci = uci();
        run(&mut uci, "position startpos").unwrap();
        let (_, out) = run(&mut uci, "go").unwrap();

        let parsed = AbstractMove::from_uci(bestmove(&out)).unwrap();
        assert!(uci.board().resolve_move(parsed).is_ok());
    }

    #[test]
    fn go_reports_info_before_bestmove() {
        let mut uci = uci();
        let (_, out) = run(&mut uci, "go depth 2").unwrap();
        let lines: Vec<&str> = out.lines().collect();

        // one per depth, the last with the move that gets played
        assert_eq!(lines.len(), 3, "{out}");
        assert!(lines[0].starts_with("info depth 1 "), "{out}");
        assert!(lines[1].starts_with("info depth 2 "), "{out}");
        assert!(
            lines[1].ends_with(&format!(" pv {}", bestmove(&out))),
            "{out}"
        );
    }

    #[test]
    fn go_sees_repetitions_of_the_game() {
        // Black is lost, but Kh8 brings back a position the game already had twice
        let mut uci = uci();
        let moves = "g8h8 b1c1 h8g7 c1b1 g7h8 b1c1 h8g8 c1b1";
        run(&mut uci, &format!("position fen {LOST_KING} moves {moves}")).unwrap();
        let (_, out) = run(&mut uci, "go depth 3").unwrap();

        assert_eq!(bestmove(&out), "g8h8", "{out}");
        assert!(out.contains(" score cp 0 "), "{out}");
    }

    #[test]
    fn stop_without_a_search_does_nothing() {
        let mut uci = uci();
        let (control, out) = run(&mut uci, "stop").unwrap();
        let lines: Vec<&str> = out.lines().collect();

        assert_eq!(lines.len(), 0, "{out}");
        assert_matches!(control, Control::Continue);
    }

    /// Far deeper than a search can get in a test: only `stop` ends it in time
    const LONG_SEARCH: &str = "go depth 64";

    #[test]
    fn stop_ends_the_search_with_a_move() {
        let mut uci = uci();
        uci.handle(LONG_SEARCH).unwrap();
        let (control, out) = run(&mut uci, "stop").unwrap();

        assert_matches!(control, Control::Continue);
        let parsed = AbstractMove::from_uci(bestmove(&out)).unwrap();
        assert!(uci.board().resolve_move(parsed).is_ok(), "{out}");
    }

    #[test]
    fn isready_answers_while_searching() {
        let mut uci = uci();
        uci.handle(LONG_SEARCH).unwrap();
        uci.handle("isready").unwrap();

        // the search goes on, and readyok didn't wait for it
        assert!(
            uci.search
                .as_ref()
                .is_some_and(|search| !search.is_finished())
        );
        let out = uci.out.take();
        assert!(out.lines().any(|line| line == "readyok"), "{out}");
        assert!(!out.contains("bestmove"), "{out}");

        run(&mut uci, "stop").unwrap();
    }

    #[test]
    fn quit_stops_the_search() {
        let mut uci = uci();
        uci.handle(LONG_SEARCH).unwrap();
        let (control, out) = run(&mut uci, "quit").unwrap();

        assert_matches!(control, Control::Quit);
        bestmove(&out);
    }

    #[test]
    fn the_table_comes_back_after_a_search() {
        let mut uci = uci();
        run(&mut uci, "go depth 2").unwrap();
        assert!(uci.search.is_none());
        assert!(uci.search_memory.is_some());

        // so a new game can clear it, and the next search use it
        run(&mut uci, "ucinewgame").unwrap();
        let (_, out) = run(&mut uci, "go depth 2").unwrap();
        bestmove(&out);
    }

    #[test]
    fn a_new_go_waits_for_the_last_search() {
        let mut uci = uci();
        uci.handle("go depth 3").unwrap();
        let (_, out) = run(&mut uci, "go depth 1").unwrap();

        // both searches finished, the first one before the second started
        let bestmoves: Vec<usize> = out
            .lines()
            .enumerate()
            .filter(|(_, line)| line.starts_with("bestmove "))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(bestmoves.len(), 2, "{out}");
        assert!(
            out.lines()
                .nth(bestmoves[0] + 1)
                .unwrap()
                .starts_with("info depth 1 "),
            "{out}"
        );
    }

    #[test]
    fn the_hash_option_sets_the_size_of_the_table() {
        let mut uci = uci();
        // names don't depend on case
        for (line, megabytes) in [
            ("setoption name Hash value 2", 2),
            ("setoption name hash value 1", 1),
        ] {
            let (_, out) = run(&mut uci, line).unwrap();
            assert_eq!((out.as_str(), uci.hash_mb), ("", megabytes), "{line}");
        }
        let (_, out) = run(&mut uci, "go depth 3").unwrap();
        bestmove(&out);

        for line in [
            "setoption name Hash value 0",
            "setoption name Hash value 65537",
            "setoption name Hash value x",
            "setoption name Hash",
            "setoption Hash value 16",
        ] {
            assert_matches!(
                run(&mut uci, line),
                Err(UciError::UnexpectedArgs(_)),
                "{line}"
            );
        }
        assert_eq!(uci.hash_mb, 1);
    }

    #[test]
    fn an_unknown_option_gets_ignored() {
        let mut uci = uci();
        let (control, out) = run(&mut uci, "setoption name Nullmove value true").unwrap();
        let lines: Vec<&str> = out.lines().collect();

        assert_eq!(lines.len(), 0, "{out}");
        assert_matches!(control, Control::Continue);
    }

    #[test]
    fn go_without_legal_moves() {
        let mut uci = uci();
        // Fool's mate: white is checkmated.
        run(&mut uci, "position startpos moves f2f3 e7e5 g2g4 d8h4").unwrap();
        let (_, out) = run(&mut uci, "go").unwrap();
        assert_eq!(out, "bestmove 0000\n");
    }

    #[test]
    fn go_with_search_args_still_answers() {
        let mut uci = uci();
        let (_, out) = run(&mut uci, "go wtime 1000 btime 1000").unwrap();
        bestmove(&out);
    }

    #[test]
    fn go_ignores_unsupported_options() {
        let mut uci = uci();
        let (_, out) = run(
            &mut uci,
            "go ponder depth 1 nodes 500 searchmoves e2e4 d2d4",
        )
        .unwrap();
        bestmove(&out);
    }

    /// Black to move and mated, so the search has nothing to do

    #[test]
    fn an_infinite_search_writes_its_bestmove_only_after_stop() {
        let mut uci = uci();
        run(&mut uci, &format!("position fen {MATED}")).unwrap();
        uci.handle("go infinite").unwrap();
        // long after the search itself ended
        thread::sleep(Duration::from_millis(100));
        assert!(!uci.out.take().contains("bestmove"));

        let (_, out) = run(&mut uci, "stop").unwrap();
        assert_eq!(bestmove(&out), "0000");
    }

    #[test]
    fn a_command_that_waits_for_the_search_ends_an_infinite_one() {
        // the GUI forgot the `stop`, and waiting would hang
        for command in [
            "ucinewgame",
            "go depth 1",
            "bench search 1",
            "setoption name Hash value 2",
        ] {
            let mut uci = uci();
            uci.handle("go infinite").unwrap();
            let (_, out) = run(&mut uci, command).unwrap();
            assert!(out.contains("bestmove"), "{command}: {out}");
        }
    }

    #[test]
    fn go_limits_parse() {
        let ms = Duration::from_millis;
        assert_eq!(
            parse_go(&[
                "wtime", "300000", "btime", "-20", "winc", "2000", "binc", "0"
            ])
            .unwrap(),
            Limits {
                time: [Some(ms(300_000)), Some(ms(0))],
                inc: [ms(2_000), ms(0)],
                ..Limits::default()
            }
        );
        assert_eq!(
            parse_go(&[
                "infinite",
                "depth",
                "7",
                "movetime",
                "500",
                "movestogo",
                "12",
                "nodes",
                "5000000000"
            ])
            .unwrap(),
            Limits {
                depth: Some(7),
                movetime: Some(ms(500)),
                movestogo: Some(12),
                nodes: Some(5_000_000_000),
                infinite: true,
                ..Limits::default()
            }
        );
        assert_eq!(parse_go(&[]).unwrap(), Limits::default());
        assert_eq!(
            parse_go(&["ponder", "wtime", "1000"]).unwrap(),
            Limits {
                time: [Some(ms(1_000)), None],
                ponder: true,
                ..Limits::default()
            }
        );
    }

    // ponder

    /// Polls `uci`'s output until a `bestmove` shows up, for up to `limit`
    fn wait_for_bestmove(uci: &Uci<SharedBuffer>, limit: Duration) -> Option<String> {
        let start = Instant::now();
        let mut out = String::new();
        while start.elapsed() < limit {
            out.push_str(&uci.out.take());
            if out.contains("bestmove") {
                return Some(out);
            }
            thread::sleep(Duration::from_millis(5));
        }
        None
    }

    #[test]
    fn a_pondering_search_writes_its_bestmove_only_after_ponderhit() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        // a search that ends by itself long before the `ponderhit`
        uci.handle("go ponder depth 2").unwrap();
        thread::sleep(Duration::from_millis(100));
        assert!(!uci.out.take().contains("bestmove"));

        let (_, out) = run(&mut uci, "ponderhit").unwrap();
        bestmove(&out);
        assert!(!uci.ponder.is_pondering());
    }

    #[test]
    fn pondering_ignores_the_clock_until_ponderhit() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        // a second on the clock gives a move a few tens of milliseconds, 120 at most
        uci.handle("go ponder wtime 1000 btime 1000").unwrap();
        thread::sleep(Duration::from_millis(400));
        assert!(
            !uci.out.take().contains("bestmove"),
            "it stopped pondering by itself"
        );

        uci.handle("ponderhit").unwrap();
        let hit = Instant::now();
        let out = wait_for_bestmove(&uci, Duration::from_secs(2))
            .expect("a bestmove after the ponderhit");
        // pondered longer than the move was meant to take: it answers at once, rather
        // than finish an iteration that started deep while pondering
        assert!(
            hit.elapsed() < Duration::from_millis(100),
            "{:?}",
            hit.elapsed()
        );
        bestmove(&out);
        uci.wait_search().unwrap();
    }

    #[test]
    fn stop_while_pondering_answers_at_once() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        uci.handle("go ponder wtime 100000 btime 100000").unwrap();
        thread::sleep(Duration::from_millis(50));

        let (_, out) = run(&mut uci, "stop").unwrap();
        let parsed = AbstractMove::from_uci(bestmove(&out)).unwrap();
        assert!(uci.board().resolve_move(parsed).is_ok(), "{out}");
        // and the next search isn't held
        assert!(!uci.ponder.is_pondering());
        let (_, out) = run(&mut uci, "go depth 2").unwrap();
        bestmove(&out);
    }

    #[test]
    fn ponderhit_without_pondering_does_nothing() {
        let mut uci = uci();
        let (_, out) = run(&mut uci, "ponderhit").unwrap();
        assert_eq!(out, "");
    }

    #[test]
    fn bestmove_names_the_reply_to_ponder_on() {
        let mut uci = uci();
        let (_, out) = run(&mut uci, "go depth 6").unwrap();
        let last = out.lines().last().unwrap();
        let [_, best, "ponder", reply] = last.split_whitespace().collect::<Vec<_>>()[..] else {
            panic!("no ponder move in {last}");
        };
        let (_, after) = uci
            .board()
            .resolve_move(AbstractMove::from_uci(best).unwrap())
            .unwrap();
        assert!(
            after
                .resolve_move(AbstractMove::from_uci(reply).unwrap())
                .is_ok(),
            "{last}"
        );
    }

    #[test]
    fn the_book_doesnt_answer_a_go_ponder() {
        let mut uci = uci();
        let path = e4_book("book-ponder");
        run(&mut uci, &format!("setoption name BookFile value {path}")).unwrap();
        run(&mut uci, "setoption name OwnBook value true").unwrap();
        uci.out.take();

        uci.handle("go ponder depth 1").unwrap();
        thread::sleep(Duration::from_millis(50));
        assert!(!uci.out.take().contains("bestmove"));
        let (_, out) = run(&mut uci, "stop").unwrap();
        assert!(!out.contains("book move"), "{out}");
        std::fs::remove_file(path).unwrap();
    }

    // eval noise

    #[test]
    fn eval_noise_is_an_option_within_bounds() {
        let mut uci = uci();
        run(&mut uci, "setoption name EvalNoise value 5").unwrap();
        assert_eq!(uci.eval_noise.amplitude, 5);
        for wrong in ["51", "-1", "lots"] {
            assert!(run(&mut uci, &format!("setoption name EvalNoise value {wrong}")).is_err());
        }
        assert_eq!(uci.eval_noise.amplitude, 5);
    }

    #[test]
    fn variety_is_an_option_within_bounds() {
        let mut uci = uci();
        run(&mut uci, "setoption name Variety value 30").unwrap();
        assert_eq!(uci.variety, 30);
        for wrong in ["1201", "-1", "some"] {
            assert!(run(&mut uci, &format!("setoption name Variety value {wrong}")).is_err());
        }
        assert_eq!(uci.variety, 30);
    }

    #[test]
    fn a_search_with_variety_plays_a_legal_move() {
        for variety in [0, 30] {
            let mut uci = uci();
            run(&mut uci, &format!("setoption name Variety value {variety}")).unwrap();
            run(&mut uci, "position startpos moves e2e4").unwrap();
            let (_, out) = run(&mut uci, "go depth 5").unwrap();
            let parsed = AbstractMove::from_uci(bestmove(&out)).unwrap();
            assert!(uci.board().resolve_move(parsed).is_ok(), "{variety}: {out}");
        }
    }

    #[test]
    fn every_game_gets_its_own_noise() {
        let mut uci = uci();
        let seed = uci.eval_noise.seed;
        run(&mut uci, "position startpos moves e2e4").unwrap();
        assert_eq!(uci.eval_noise.seed, seed);
        run(&mut uci, "ucinewgame").unwrap();
        assert_ne!(uci.eval_noise.seed, seed);
    }

    #[test]
    fn go_invalid_args() {
        let mut uci = uci();
        for line in [
            "go depth",
            "go depth x",
            "go wtime 100 btime",
            "go movetime 1.5",
        ] {
            assert!(
                matches!(run(&mut uci, line), Err(UciError::UnexpectedArgs(_))),
                "{line}"
            );
        }
    }

    fn perft_lines(uci: &mut Uci<SharedBuffer>, depth: u32) -> Vec<String> {
        let (_, out) = run(uci, &format!("go perft {depth}")).unwrap();
        out.lines().map(str::to_string).collect()
    }

    #[test]
    fn king_self_capture_is_an_option() {
        let mut uci = uci();
        let (_, out) = run(&mut uci, "uci").unwrap();
        assert!(out.contains("option name KingSelfCapture type check default false\n"));

        let escape = "position fen 6k1/8/8/8/8/8/5PPP/r5K1 w - - 0 1 moves g1g2";
        assert!(matches!(
            run(&mut uci, escape),
            Err(UciError::IllegalMove(_))
        ));

        run(&mut uci, "setoption name KingSelfCapture value true").unwrap();
        run(&mut uci, escape).unwrap();
        assert_eq!(uci.board().to_fen(), "6k1/8/8/8/8/8/5PKP/r7 b - - 0 1");
        // the rule stays for the next game and its moves
        run(&mut uci, "ucinewgame").unwrap();
        assert!(uci.board().king_self_capture());
        let (_, out) = run(&mut uci, "position fen 6k1/8/8/8/8/8/5PPP/r5K1 w - - 0 1").unwrap();
        assert!(out.is_empty());
        let (_, out) = run(&mut uci, "go depth 3").unwrap();
        assert!(out.contains("bestmove g1"), "{out}");
        let (_, out) = run(&mut uci, "d").unwrap();
        assert!(out.contains("Checkers: a1\n"), "{out}");

        run(&mut uci, "setoption name KingSelfCapture value false").unwrap();
        assert!(!uci.board().king_self_capture());
        assert!(run(&mut uci, "setoption name KingSelfCapture value maybe").is_err());
    }

    #[test]
    fn go_perft_startpos() {
        let mut uci = uci();
        let lines = perft_lines(&mut uci, 1);
        assert_eq!(lines.len(), 21);
        assert!(lines.contains(&"e2e4: 1".to_string()));
        assert_eq!(lines.last().unwrap(), "Nodes searched: 20");

        let lines = perft_lines(&mut uci, 3);
        assert!(lines.contains(&"e2e4: 600".to_string()));
        assert_eq!(lines.last().unwrap(), "Nodes searched: 8902");
    }

    #[test]
    fn go_perft_uses_current_position() {
        let mut uci = uci();
        run(&mut uci, &format!("position fen {KIWIPETE}")).unwrap();
        assert_eq!(
            perft_lines(&mut uci, 2).last().unwrap(),
            "Nodes searched: 2039"
        );
    }

    #[test]
    fn go_perft_without_moves() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves f2f3 e7e5 g2g4 d8h4").unwrap();
        assert_eq!(perft_lines(&mut uci, 1), ["Nodes searched: 0"]);
    }

    #[test]
    fn go_perft_invalid_depth() {
        let mut uci = uci();
        for line in [
            "go perft",
            "go perft 0",
            "go perft -1",
            "go perft abc",
            "go perft 2 3",
        ] {
            assert!(
                matches!(run(&mut uci, line), Err(UciError::UnexpectedArgs(_))),
                "{line}"
            );
        }
    }

    #[test]
    fn d_prints_board_and_fen() {
        let mut uci = uci();
        run(&mut uci, "position startpos moves e2e4").unwrap();
        let (control, out) = run(&mut uci, "d").unwrap();

        assert_eq!(control, Control::Continue);
        assert!(out.contains(&uci.board().to_string()), "{out}");
        assert!(
            out.contains("rnbqkbnr/pppppppp/8/8/4P3/8/PPPP1PPP/RNBQKBNR b KQkq - 0 1"),
            "{out}"
        );
    }

    #[test]
    fn debug_on_adds_timing_to_perft() {
        let mut uci = uci();
        assert!(
            !perft_lines(&mut uci, 1)
                .iter()
                .any(|l| l.starts_with("info"))
        );

        run(&mut uci, "debug on").unwrap();
        let lines = perft_lines(&mut uci, 1);
        let info = &lines[lines.len() - 2];
        assert!(info.starts_with("info time "), "{info}");
        assert!(info.contains(" nodes 20 nps "), "{info}");
        // still last, so scripts comparing against Stockfish keep working
        assert_eq!(lines.last().unwrap(), "Nodes searched: 20");

        run(&mut uci, "debug off").unwrap();
        assert!(
            !perft_lines(&mut uci, 1)
                .iter()
                .any(|l| l.starts_with("info"))
        );
    }

    #[test]
    fn debug_invalid_args() {
        let mut uci = uci();
        for line in ["debug", "debug maybe"] {
            assert!(
                matches!(run(&mut uci, line), Err(UciError::UnexpectedArgs(_))),
                "{line}"
            );
        }
    }

    #[test]
    fn bench_search_command() {
        let mut uci = uci();
        let (control, out) = run(&mut uci, "bench search 1").unwrap();
        assert_eq!(control, Control::Continue);
        assert_eq!(
            out.lines().filter(|l| l.contains(" depth 1 ")).count(),
            6,
            "{out}"
        );
        assert!(out.contains("Nodes searched  : "), "{out}");
    }

    #[test]
    fn bench_invalid_args() {
        let mut uci = uci();
        for line in [
            "bench perft",
            "bench search 0",
            "bench search x",
            "bench search 2 3",
        ] {
            assert!(
                matches!(run(&mut uci, line), Err(UciError::UnexpectedArgs(_))),
                "{line}"
            );
        }
    }

    #[test]
    #[ignore = "slow in debug builds; run with cargo test --release -- --ignored"]
    fn bench_command() {
        let mut uci = uci();
        let (control, out) = run(&mut uci, "bench").unwrap();
        assert_eq!(control, Control::Continue);
        assert!(out.contains("Nodes searched  : 37918074"), "{out}");
    }

    /// A Polyglot book of one move, 1.e4, written to a file of its own
    fn e4_book(name: &str) -> String {
        let mut bytes = Board::startpos().hash().raw().to_be_bytes().to_vec();
        // e2 is 12 and e4 28, with a weight of 1
        bytes.extend(((12u16 << 6) | 28).to_be_bytes());
        bytes.extend([0, 1, 0, 0, 0, 0]);
        let path =
            std::env::temp_dir().join(format!("runner-chess-{name}-{}.bin", std::process::id()));
        std::fs::write(&path, bytes).unwrap();
        path.to_str().unwrap().to_string()
    }

    #[test]
    fn the_book_options_are_announced() {
        let (_, out) = run(&mut uci(), "uci").unwrap();
        assert!(
            out.contains("option name OwnBook type check default false\n"),
            "{out}"
        );
        assert!(
            out.contains("option name BookFile type string default <empty>\n"),
            "{out}"
        );
    }

    #[test]
    fn the_book_plays_its_moves_without_a_search() {
        let mut uci = uci();
        let path = e4_book("book-plays");
        let (_, out) = run(&mut uci, &format!("setoption name BookFile value {path}")).unwrap();
        assert_eq!(out, format!("info string book {path}, 1 entries\n"));
        run(&mut uci, "setoption name OwnBook value true").unwrap();

        let (_, out) = run(&mut uci, "go wtime 1000 btime 1000").unwrap();
        assert_eq!(out, "info string book move e2e4\nbestmove e2e4\n");

        // out of the book, the search plays
        run(&mut uci, "position startpos moves e2e4").unwrap();
        let (_, out) = run(&mut uci, "go depth 2").unwrap();
        assert!(out.starts_with("info depth 1 "), "{out}");
        bestmove(&out);
        std::fs::remove_file(path).unwrap();
    }

    #[test]
    fn the_book_stays_out_of_analyses_and_when_turned_off() {
        let mut uci = uci();
        let path = e4_book("book-off");
        run(&mut uci, &format!("setoption name BookFile value {path}")).unwrap();

        uci.handle("go infinite").unwrap();
        uci.handle("stop").unwrap();
        let out = uci.out.take();
        assert!(out.starts_with("info depth 1 "), "{out}");

        run(&mut uci, "setoption name OwnBook value false").unwrap();
        let (_, out) = run(&mut uci, "go depth 1").unwrap();
        assert!(out.starts_with("info depth 1 "), "{out}");

        run(&mut uci, "setoption name ownbook value TRUE").unwrap();
        let (_, out) = run(&mut uci, "go depth 1").unwrap();
        assert_eq!(bestmove(&out), "e2e4");
        assert_matches!(
            run(&mut uci, "setoption name OwnBook value maybe"),
            Err(UciError::UnexpectedArgs(_))
        );
        assert!(uci.own_book);
        std::fs::remove_file(path).unwrap();
    }

    /// 1.e4 with white, the Sicilian, 1...e5 or the Caro-Kann against it, and the King's
    /// Indian against 1.d4
    #[test]
    fn the_engine_plays_its_own_book_once_turned_on() {
        let mut uci = Uci::new(SharedBuffer::default());
        // rating lists play from their own books, so it starts turned off
        let (_, out) = run(&mut uci, "go depth 1").unwrap();
        assert!(out.starts_with("info depth 1 "), "{out}");

        run(&mut uci, "setoption name OwnBook value true").unwrap();
        for (position, expected) in [
            ("startpos", &["e2e4"][..]),
            ("startpos moves e2e4", &["c7c5", "e7e5", "c7c6"]),
            ("startpos moves d2d4", &["g8f6"]),
            ("startpos moves e2e4 e7e5", &["g1f3", "f2f4"]),
        ] {
            run(&mut uci, &format!("position {position}")).unwrap();
            let (_, out) = run(&mut uci, "go wtime 1000 btime 1000").unwrap();
            assert!(out.starts_with("info string book move "), "{out}");
            assert!(expected.contains(&bestmove(&out)), "{position}: {out}");
        }
    }

    #[test]
    fn a_book_that_does_not_open_leaves_none() {
        let mut uci = uci();
        let path = e4_book("book-none");
        run(&mut uci, &format!("setoption name BookFile value {path}")).unwrap();
        assert!(uci.book.is_some());

        assert_matches!(
            run(
                &mut uci,
                "setoption name BookFile value /nonexistent/book.bin"
            ),
            Err(UciError::Book(_, BookError::Io(_)))
        );
        assert!(uci.book.is_none());

        run(&mut uci, &format!("setoption name BookFile value {path}")).unwrap();
        // back to the engine's own
        let (_, out) = run(&mut uci, "setoption name BookFile value <empty>").unwrap();
        assert_eq!(out, "");
        assert_eq!(
            uci.book.as_ref().map(Book::len),
            Some(Book::builtin().len())
        );

        std::fs::write(&path, [0; 20]).unwrap();
        assert_matches!(
            run(&mut uci, &format!("setoption name BookFile value {path}")),
            Err(UciError::Book(_, BookError::Truncated(20)))
        );
        std::fs::remove_file(path).unwrap();
    }
}
