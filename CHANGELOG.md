# Changelog

Every version is a git tag, built into `engines/` by `scripts/build-engine.sh`.

- **Bench** is the node count of `runner-chess bench search`, measured on each tag's
  own binary: at depth 6 up to 1.15.0, at depth 15 after it, where 1.15.0 counts
  1980407. It only changes when the search does, so a refactor keeps it and any other
  change shows up in it.
- **Strength** is what was measured with `scripts/match.sh` against the previous
  version, unless stated otherwise. Where nothing is listed, no match was recorded.

## 1.15.1 - 2026-12-07

The same search, faster: the moves of a node are generated only when their turn comes.

### Changed
- The noisy moves are generated when the picker gets to them, in `negamax` and in
  quiescence, and the quiet ones too up to depth 8, so that a node that cuts on the
  move from the table or on a capture never generates nor keys the rest. That move is
  checked by `Board::is_pseudo_legal`, without generating.
- The quiet moves still get the keys of the start of the node: `MoveOrdering` keeps a
  journal of the writes to the histories while a node waits, takes them back to key
  the moves and puts them again. Deeper than 8 they are keyed at the start, as
  before, which keeps the journal short.

### Measured
- Bench: 1980407, the same, as are the node counts at depths 18 and 21.
- Speed, 7 interleaved rounds of `bench search` on an Apple M4 Pro: the best time
  6.0% shorter at depth 15, 4.7% at 18 and 8.2% at 21, and the median about 8% at the
  three.
  No match was played, the tree being the same.
- Under cachegrind, on `bench search`: 5.5% fewer instructions and 7.8% fewer misses
  of the L1 data cache.
- Tried and left out: a copy of the histories at each node in place of the journal,
  19 KB a node, which cost about 15%, more than the gain.

## 1.15.0 - 2026-12-02

### Changed
- A new network, `nets/net-013.bin`, the same `(768x4hm -> 256)x2 -> 1x8` trained the
  same way on 556 million positions: 263 million of 1.14.1, with those of 1.8.0 and
  1.7.0. The engine divides its output by 1.17, from 1.08, to keep the scale of the
  scores.
- `pub` only for what `main.rs` uses, `#[must_use]` on the methods that return a
  changed copy, and `generate_captures`, which nothing called, removed.

### Measured
- Bench: 21695, from 19726. At depths 10, 13 and 16 the node counts stay within 2% of
  1.14.1's, to either side.
- Strength: +29.4 ± 13.3 Elo against master with net-012, an SPRT [0, 10] accepted
  after 734 games (145 wins, 83 losses, 506 draws) on an m8g.4xlarge, at 10+0.1 here
  scaled by its speed.
- Against Stockfish 19 limited by `UCI_Elo = 3190`, its highest, at 10+0.1 with a
  thread and 16 MB each, from `8moves_v3.pgn`: +69 ± 26 Elo in 400 games (161 wins, 83
  losses, 156 draws). Unlimited, it won 32 of 37 games and drew 5.
- Against Stockfish 19 at depth 18, on the 2934 positions: an error of 88 as a static
  evaluation, from 90, and of 78 at 5000 nodes, the same; with the kings on opposite
  wings, 106 and 86, from 107 and 84.
- Quantisation moves the output by up to 10.4 centipawns on the reference positions.
- Tried and left out, against this version: the evaluation scaled by
  `(200 - halfmove clock) / 200`, so that the search sees the draw of the fifty moves
  coming, -6.9 ± 5.2 Elo in 3820 games at 10+0.1, an SPRT [0, 5] stopped at LLR -2.71.

## 1.14.1 - 2026-11-28

The same search, faster on Linux, and the first version with binaries in a release.

### Changed
- The buckets of the transposition table are aligned to their 32 bytes, so that none
  crosses a cache line: glibc starts a big allocation 16 bytes into its page, which
  left half of them on two lines, the second one out of the prefetch.

### Added
- `.github/workflows/release.yml`: a tag builds the binaries for Linux and Windows
  (x86-64-v3 and x86-64-v2), Linux arm64 and macOS arm64, checks the bench of each
  against the one written here, and publishes them as a release.

### Measured
- Bench: 19726, the same.
- Speed, 25 interleaved rounds of `bench search 19` on a Linux runner of GitHub (Xeon
  6975P-C, x86-64-v3, static glibc): a median of 3842 ms, from 4278, 10% less, for the
  same 8,810,779 nodes. On macOS the table was aligned already, and nothing changes.
  Not measured on Windows.

## 1.14.0 - 2026-11-26

Singular extensions, and continuation history in the reductions.

### Added
- Singular extensions: at depth 8 or more, with a move of the table from a search at
  most 3 plies shallower, the node is searched again without it, to half the depth and
  on a null window a centipawn a ply below its score. If no other move gets there, it
  is searched a ply deeper, and two when they stay 20 centipawns further below, off
  the principal variation and at most 6 times in a line. If the others reach even
  beta, the node cuts (multi-cut), and if only the score of the table does, the move
  gets a ply less. The search without the move doesn't probe nor store in the table.

### Changed
- The late move reductions look at the history plus the continuation history, the key
  of the order of the quiet moves, with the divisor tuned for the history alone.
- Less of the soft limit in the opening: 75% at the first move, growing in a line to
  all of it at move 15, unless the time is for this move (`movetime`) or for a number
  of them (`movestogo`). And 20 moves to go by default, from 25. Not measured.

### Measured
- Bench: 19726, from 19711: singular extensions start deeper than its depth 6. To depth
  16 they search 2,880,539 nodes, from 1,971,454.
- Strength, each against the version before it at 10+0.1, SPRT [0, 10] passed:
  continuation history in the reductions, +9.3 ± 6.8 Elo in 2914 games; the extension
  with multi-cut, +14.0 ± 8.6 in 1568; the ply less and the two plies more, +17.5 ± 9.3
  in 1074.
- The ply less alone was neutral: +1.7 ± 8.4 in 1678 games, stopped at LLR -0.24, with
  the tree 38% larger than without singular extensions, from 88%.
- Tried and left out, against this version: capture history, by piece, square and
  victim, as the tiebreak of MVV-LVA in place of the attacker, -0.4 ± 10.0 Elo in 1000
  games; and also moving the SEE threshold of the captures in `negamax`, -0.7 ± 10.0
  in 1022, for 1.5% fewer nodes a second. Both stopped as neutral.

## 1.13.0 - 2026-11-24

Correction history, and `improving` from the raw evaluation.

### Added
- Pawn correction history: how far the searches of the positions with each pawn
  structure ended from their static evaluation, by side to move (64 KB). A node learns
  when its best move is quiet, its score isn't a mate and its bound is on the far side
  of the evaluation, deeper searches weighing more. Every static evaluation gets up to
  64 centipawns of it, except without pawns, where the dead draws stay exact.

### Changed
- `improving` compares the raw evaluations, not the ones refined by the table entry,
  which could be the score of a search.

### Measured
- Bench: 19711, from 20293 (20080 with `improving` alone).
- Strength: correction history, +14.8 ± 9.3 Elo in 1644 games at 10+0.1, SPRT [0, 10]
  passed, on a c8g.16xlarge with 60 games at a time and wins adjudicated at 600
  centipawns. `improving`, +4.3 ± 6.2 against 1.12.0 in 3240 games (LOS 91%), SPRT
  stopped at LLR 0.88 and taken for the sign.

## 1.12.0 - 2026-11-22

Continuation history.

### Added
- Continuation history: for each quiet move, how it did after the move one ply before
  and after the move two plies before, each in a table indexed by that move's piece and
  square and by its own (1.2 MB of `i16`). It learns at beta cutoffs with the bonus and
  the gravity of the history, and is added to it in the order of the quiet moves. The
  late move reductions still look at the history alone.

### Measured
- Bench: 20293, from 19987.
- Strength: +31.8 ± 13.4 Elo against 1.11.0 in 646 games at 10+0.1, SPRT [0, 10]
  passed, after +20.9 ± 10.9 in 1050 against 1.11.0 without the evaluation before the
  probe in `negamax`, also passed.
- To depth 16 on 600 positions of the ruler: about the same nodes (151.0 million, from
  150.4) and 4.5% slower, so the gain shows only in games.

## 1.11.0 - 2026-11-21

The transposition table in quiescence.

### Changed
- Quiescence uses the table: it probes and cuts on any bound, off the principal
  variation, tries the table's move first when it is a capture, stands pat on the
  static evaluation refined by the entry, and stores with depth 0 and the alpha from
  before standing pat. An entry of depth 0 never cuts in `negamax`.
- A search 3 plies or more shallower than the entry of its position keeps it, and only
  gives it its move, unless its bound is exact or the entry is from an earlier search.
  An entry of quiescence never replaces a deeper one of its position, nor pushes a
  deeper one of this search out of the second slot of a bucket.
- No table cutoffs on the principal variation: only the root was left out.
- Internal iterative reduction also where the entry comes from quiescence.
- The evaluation comes before the table probe, in quiescence and in `negamax`: it
  gives the prefetch time to arrive (see "Tried and left out").

### Measured
- Bench: 19987, from 22463.
- Strength: +17.3 ± 9.8 Elo against 1.10.0 in 1266 games at 10+0.1, SPRT [0, 10]
  passed, after +26.2 ± 12.6 in 852, also passed. Both before the evaluation moved in
  `negamax`, which keeps the tree.
- To depth 16 on 600 positions of the ruler (`engines/tools/ttd.py`): 150.4 million
  nodes, from 161.3. In time, 2.5% faster than 1.10.0 on Graviton4 and the same on Zen
  4 and the M4, then 2.3%, 1.4% and 2.9% faster with the evaluation before the probe in
  `negamax`.

## 1.10.0 - 2026-11-17

Options and tooling: with the defaults, the engine plays as 1.9.0.

### Added
- Pondering: the `Ponder` option, `bestmove` with the reply the search expects, `go
  ponder` with the clock held until `ponderhit`, from when the budget counts as if the
  search had started then, and `stop` while pondering.
- `EvalNoise` (0 to 50 centipawns, 0 by default): a number added to every static
  evaluation, from the hash of the position and a seed of each game, so that games
  don't repeat.
- `Variety` (0 to 1200 centipawns, 0 by default): one of the moves within that margin
  of the best one in the last full iteration, at random, weighing by how close they are.
- `datagen --variety <cp>` and `--variety-plies <n>` (20): the `Variety` of the search
  in the first plies after the opening. A position is kept when the best move of its
  search is quiet, whatever the move played.
- A README, and the GPL-3.0 as the license.

### Changed
- `OwnBook` is off by default: rating lists and match runners use their own openings.
- `datagen --openings` instead of `--book`, as fastchess names a file of start
  positions.
- `infra/`: the bucket expires prepared data after 30 days, and abandoned multipart
  uploads after one; validation sets live in `validation/`.

### Measured
- Bench: 22463, as 1.9.0, and the same node count at depth 13 on every commit since.
  The same speed: 4.04 to 4.14 million nodes a second on the search bench at depth 16,
  against 4.01 to 4.09 for 1.9.0.
- Tried and left out: data played with `--variety 40` in the first 20 plies, against
  the same amount without, 42.8 million positions each, trained as net-012: +2.3 ±
  14.1 Elo in 920 games, neutral. The margin barely changes the games.

## 1.9.0 - 2026-11-05

### Changed
- A network with king buckets, `nets/net-012.bin`, `(768x4hm -> 256)x2 -> 1x8`: each
  view mirrors the board to keep its own king on files a to d, and has a first layer
  for each of 4 regions of it, castled in the corner, at home in the middle, on the
  second rank, further up. A view refreshes when its king changes region. Trained with
  a factoriser on 329 million positions, the 203 million of 1.8.0 played on AWS with
  those of 1.7.0 and 1.5.0, and with `wdl = 0.3`, the score of the search weighing more
  than the result of the game. The engine divides its output by 1.08, from 1.13, to keep
  the scale of 1.8.0.

### Added
- The trainer's `--king-buckets` and `--wing-outputs`, and the engine's `KING_BUCKETS`
  and `WING_OUTPUTS`; `validate` reads `quantised.bin`, takes the same flags, and gives
  one position's score with `--fen`.
- `data/validation-1.8.0.data`, 4 million positions of 1.8.0 that no network trained on.
- `infra/`: a prepare job that makes the training data on a worker, `prepare` and
  `fetch` for it, and `upload` for generations played here; the worker's user data goes
  gzipped, past the 16 KB limit, and its log reaches the bucket during an SPRT too.

### Measured
- Bench: 22463 (from 22710).
- Strength: +86.4 ± 24.6 Elo against 1.8.0, an SPRT [0, 10] accepted after 320 games
  (114 wins, 36 losses, 170 draws) on a c7g.4xlarge at 20.4+0.20, 10+0.1 here scaled by
  its speed.
- Along the way, at 10+0.1 here: net-011, the same data on net-010's network, +35.2 ±
  15.3 against 1.8.0 (654 games); net-012 +27.4 ± 13.7 against net-011 (888 games), and
  +31.9 ± 14.2 against net-011 trained with `wdl = 0.3`, the gain of the buckets alone
  (700 games).
- Tried and left out: 16 output buckets by the wings of the kings, +4.6 ± 20.8 in 300
  games; the king buckets with `wdl = 0.5`, 0.0 ± 22.6 in 342 games; the 203 million
  positions of 1.8.0 alone, +13.8 ± 16.7 against 1.8.0 in 580 games. See
  `docs/nnue.md`.
- Against Stockfish 19 at depth 18, on the 2934 positions: an error of 90 as a static
  evaluation, from 99, and of 77 at 5000 nodes, from 85. On validation-1.8.0, an error
  against the score of the search of 0.00521, from net-011's 0.00648.
- Quantisation moves the output by up to 10.1 centipawns on the reference positions,
  from 20.3; the test allows 1% of the score in the won endgames.
- A search test's threshold on the static evaluation of a fork became "above a draw":
  net-012 sees some of the fork already.

## 1.8.0 - 2026-11-04

### Changed
- A network trained on the first generation played on AWS, `nets/net-010.bin`: the
  games of 1.7.0, 90 million positions, with those of 1.5.0 and 1.1.1, 156 million, on
  the same network as net-009. It gives 1.13 times the scores of its data.
- `datagen` writes its lines as `<FEN>|<centipawns>|<result>`, without the spaces around
  `|`: 4 bytes less a line, about 6% of the text. bullet reads both, and so does
  `scripts/attack-starts.py`.

### Added
- `infra/`, a CDK project for AWS: Spot workers that play datagen jobs and SPRTs, and
  a benchmark of instances, in `infra/README.md`.

### Measured
- Bench: 22710 (from 22792).
- Strength: +63.5 ± 21.9 Elo against 1.7.0 at 10+0.1, an SPRT [0, 10] accepted after
  354 games (104 wins, 40 losses, 210 draws), and no pair of games lost twice.
- Against Stockfish 19 at depth 18, on the 2934 positions, in its centipawns: an error
  of 99 as a static evaluation, from 107 with net-009, and of 85 at 5000 nodes, from
  91. The networks of the same generation alone, net-010-a, and of the window as
  before, net-010-b, measured worse with a search: see `docs/nnue.md`.
- Quantisation: rounding the weights moves the output by up to 20.3 centipawns on the
  reference positions, all of it toward the side to move in the openings, the bucket of
  the full board, and 6.3 at most elsewhere.
- The test that an extra piece is an advantage gives both sides a pawn: net-010 knows
  that a lone minor piece against a pawn is a draw, as it is.
- Generating data on AWS, 4 vCPUs each, built for their own CPU: 194 positions a second
  a vCPU on Graviton4, 154 on Graviton3, 219 on Zen 4, against 345 a core of the M4, and
  2.13 dollars for 100 million on Graviton3 or 4 at Spot prices.

## 1.7.0 - 2026-11-02

### Changed
- The clock lasts the game instead of half of it: a move gets `time / 25 + increment x
  25 / 4`, counting the increments to come, instead of three quarters of one. That's
  more than an increment a move, so the clock runs down until two caps keep a reserve
  of a few increments: no more than a quarter of the clock for the move, and a hard
  stop at half of it. At 10+0.1, the first 20 moves get twice the time, and a game
  ends with 0.8 seconds left instead of 5.4.

### Measured
- Bench: 22792 (unchanged).
- Strength: +69.0 ± 19.8 Elo against 1.6.0 at 10+0.1, an SPRT [0, 10] accepted after
  342 games (94 wins, 27 losses, 221 draws), none lost on time. The lowest clock of
  any game was 0.13 seconds.
- Against Stockfish at 60+0.6, 1.5.0 ended its games with 49% of the base time left,
  and Stockfish with 6%.

## 1.6.0 - 2026-11-02

### Added
- An opening book in the Polyglot format. While the position is in it, `go` answers
  at once with one of its moves, each as likely as its weight, and no search; `go
  infinite` still searches. `OwnBook` (on by default) turns it off.
- The engine's own book, built from the lines of `books/aggressive.txt`: 1.e4 with
  gambits against 1...e5 (King's, Evans, Scotch, the Two Knights) and the sharp open
  Sicilians, and with black, against 1.e4, the Najdorf and the Dragon in half of the
  games, 1...e5 with the Marshall in a third and the Caro-Kann in the rest, and the
  King's Indian and the Benko against 1.d4.
  The end of every line was checked with a depth 13 search, no worse than -0.9 for
  the side of the book. `BookFile` takes another book instead, and `<empty>` brings
  the engine's own back.
- `runner-chess book <lines> <out.bin>` writes the book of such lines as a Polyglot
  file, for GUIs and other engines.
- `scripts/match.sh` turns the engines' own books off, so that only its openings get
  played.
- `scripts/attack-starts.py`: positions with the kings castled on opposite wings, taken
  from the data of earlier generations, to start games of `datagen` from.

### Changed
- A network trained on new data, `nets/net-009.bin`: the games of 1.5.0 with those of
  1.1.1 and 0.10.0, 95 million positions, on the same network as net-008. 5 million of
  them come from games that start with the kings castled on opposite wings, where the
  network erred the most against Stockfish, at 10,000 nodes a move. It gives 1.19
  times the scores of its data.
- Faster on the same tree: `make_move` takes every kind of move through one path, and
  works the hash out once at the end; perft loops over the moves instead of an
  iterator of boards.
- On Linux, the transposition table asks for pages of 2 MB instead of 4 KB: with a
  random bucket for each probe, nearly every one also missed the TLB. Elsewhere nothing
  changes: macOS on Apple silicon already has pages of 16 KB.

### Measured
- Bench: 22792 (from 26147).
- Strength: +31.3 ± 15.6 Elo at 10+0.1 against the same code with net-008, an SPRT
  [0, 10] accepted after 836 games (234 wins, 159 losses, 443 draws).
- Against Stockfish 19 at depth 18, on 2934 positions from the middle of our games, in
  its centipawns: an error of 107 as a static evaluation, from 112 with net-008, and of
  91 searching 5000 nodes, from 94. With the kings castled on opposite wings, 94 at
  5000 nodes, from 112. The same training without the games of attacks measured the
  same, and no match was played between the two.
- On Linux, from the pull request: the prefetches of the search take 5.6% of its time
  instead of 11.8%, about 3% faster.

## 1.5.0 - 2026-10-31

### Changed
- Late move reductions start at the third move off the principal variation, instead
  of the sixth, which they still wait for on it.
- Late move pruning skips the quiet moves sooner, after half as many, where the static
  eval isn't improving: below the one of the same side two plies up, or four when that
  one was in check.

### Added
- `scripts/match.sh` and the new `scripts/train.sh` keep their output next to the games
  and the checkpoints, as `.log` files.

### Measured
- Bench: 26147 (from 26071).
- Strength, at 10+0.1, each change against the one before:
  - the reductions: +7.9 ± 7.5 Elo against 1.4.0 in 3260 games (719 wins, 645 losses,
    1896 draws), an SPRT [0, 10] stopped at an LLR of 2.03 of 2.94, as a gain this
    small takes thousands of games more to tell from 0 or 10. With net-006, +19.6 ±
    18.3 in 498;
  - the pruning: +8.7 ± 6.6 Elo, an SPRT [0, 10] accepted after 3412 games (635
    wins, 550 losses, 2227 draws).
- Improving also in reverse futility pruning, by a margin of a ply less, and in late
  move reductions, by a ply more: -2.6 ± 15.6 Elo in 678 games, not kept.
- Against Stockfish 19 limited by `UCI_Elo = 3000`, at 60+0.6 with a thread and 16 MB
  each, from `8moves_v3.pgn`: +135 ± 42 Elo in 200 games (102 wins, 28 losses, 70
  draws), so about 3135 on its scale, which is calibrated on engines, not on people.
  Four games were lost on time while the computer was busy, three of them by
  Stockfish: without them, +134.

## 1.4.0 - 2026-10-30

### Changed
- The network gets 8 output layers, one for each bucket of numbers of pieces, from the
  kings alone to the full board: `nets/net-008.bin` is net-007 with them, on the same
  data. The hidden layer stays the same for every position, and only how its neurons
  add up depends on the bucket. It gives 1.21 times the scores of its data.
- Faster on the same tree: the output layer multiplies the clamped values by the
  weights in 16 bits, 8 at once, and only then widens them. With 256 neurons it had
  become the biggest function of the search, at 18% of the time.

### Measured
- Bench: 26071 (from 31518).
- Speed: 4.37 million nodes a second on `bench search 17` on an M4 Pro, as 1.3.0 in
  the same run: the buckets cost about 2%, and the 16-bit products win it back.
- Strength: +24.1 ± 13.4 Elo against 1.3.0 at 10+0.1, an SPRT [0, 10] accepted after
  1184 games (332 wins, 250 losses, 602 draws).
- Quantisation: rounding the weights moves the output by up to 16.3 centipawns on the
  reference positions, now 9 of them, in the output buckets 7, 4, 1 and 0.

## 1.3.0 - 2026-10-30

### Changed
- A network twice as wide, `nets/net-007.bin`: 256 neurons on the data of net-006,
  trained with `wdl = 0.5` instead of 0.75, so that half of its target is the result of
  the game and half the score of the search. It gives 1.25 times the scores of its
  data, which the engine divides its output by.

### Measured
- Bench: 31518 (from 26531).
- Speed: 4.52 million nodes a second on `bench search 17` on an M4 Pro, from 5.14 with
  net-006.
- Strength: +69.3 ± 22.2 Elo against 1.2.1 at 10+0.1, an SPRT [0, 10] accepted after
  396 games (135 wins, 57 losses, 204 draws).
- The same 256 neurons trained with `wdl = 0.75` lost to net-006: by 66.4 ± 26.9 Elo in
  302 games when the output layer summed in 64 bits and searched 36% slower, and by
  about 60 at 8% slower. Their losses on a million positions of 1.2.0 that none of the
  networks trained on are in `docs/nnue.md`.

## 1.2.1 - 2026-10-30

### Changed
- Faster on the same tree:
  - a child's accumulators are written from its parent's in one pass, instead of
    copied and then changed a piece at a time;
  - the lists of moves of each ply are kept from one node to the next, instead of
    allocated for every node;
  - the legality and the checks of the moves come from what each node works out once:
    the pinned pieces, those that would uncover a check, and the squares from where
    each kind of piece checks;
  - the table entry of a child is asked from memory as the move is made.
- Each half of the output layer sums in 32 bits and both together in 64, so that a
  wider network can't overflow and still vectorises.
- Internal: the tests score positions with a search from depth 1, as the engine runs
  it, and only what a single node does by `negamax` alone.

### Added
- The `d` command also writes the hash of the position, and labels its FEN.

### Measured
- Bench: 26531 (unchanged).
- Speed: 5.14 million nodes a second on `bench search 17` on an M4 Pro, from 3.97 for
  1.2.0: 30% faster.
- Strength: +61.8 ± 21.3 Elo against 1.2.0 at 10+0.1, an SPRT [0, 10] accepted after
  398 games (116 wins, 46 losses, 236 draws), all of it from the speed.

## 1.2.0 - 2026-10-29

### Changed
- A new network of the same shape, `nets/net-006.bin`: trained on 90 million positions,
  30 million each of the games of 1.1.1, 0.10.0 and 0.9.2 against themselves, half of
  each starting from `popularpos_lichess_v3.epd`. It gives 1.57 times the scores of
  its data, and its output is still divided by 1.5.

### Measured
- Bench: 26531 (from 32169).
- Strength: +37.2 ± 17.7 Elo against 1.1.1 at 10+0.1, SPRT [0, 10] passed in 778
  games (261 wins, 178 losses, 339 draws).
- Quantisation: rounding the weights moves net-006's output by up to 2.7 centipawns on
  the reference positions, against 25 for net-005.

## 1.1.1 - 2026-10-28

### Fixed
- A search on the clock of a position without legal moves, mated or stalemated,
  panicked from depth 8 on, looking for the share of the nodes of a best move it
  doesn't have, instead of answering `bestmove 0000`.

### Measured
- Bench: 32169 (unchanged).

## 1.1.0 - 2026-10-28

### Added
- The time of a move depends on how sure the search is of it: from depth 8 on, the
  soft limit is multiplied by `(1.5 - share) * 1.35`, where share is the part of the
  nodes of the search that went to the best move. A best move that took most of them
  stops the search earlier, down to 0.675 of the limit, and one that took few lets it
  go on, up to 2.025.

### Fixed
- A draw found by the search, by repetition or by the fifty-move rule, counts as a
  node. When every move of the root was one, the search counted no node at all, which
  the time of a move divided by.

### Measured
- Bench: 32169. The search is the same as in 1.0.1: the one node more is the draws
  now counted.
- Strength: +51.6 ± 18.3 Elo against 1.0.1 at 10+0.1, an SPRT [0, 10] accepted after
  468 games (128 wins, 59 losses, 281 draws).
- Ordering the moves of the root by the nodes each took, tried before this, was
  neutral against 1.0.1 at 10+0.1: +4.4 ± 14.3 Elo in 1022 games counting only the
  last search of each move, and -4.7 ± 12.7 in 1340 adding them up. Neither was kept.

## 1.0.1 - 2026-10-28

### Added
- The `uci` command writes the name of the network before `uciok`, as an
  `info string` that GUIs show.

### Changed
- The root and quiescence get their moves from the same move picker as the other
  nodes, the only way left to order them. Quiescence takes from it only the captures
  that don't lose material in the exchange, as before.
- The history of the move ordering lives on the heap, so handing the ordering to the
  search thread copies a pointer instead of its 32 KB.

### Measured
- Bench: 32168 (unchanged).

## 1.0.0 - 2026-10-27

### Added
- The mate with bishop and knight against a lone king, which the network alone often
  missed: the side with them gets a bonus of 30 centipawns for each square the lone
  king is closer to a corner of the bishop's color, counting files plus ranks, and 15
  for each king move less between the two kings.

### Fixed
- A FEN without the halfmove clock and the move number, as En Croissant sends the
  positions of its books, starts them at 0 and 1. It used to be rejected, which left
  the engine on the position before, where it could answer with a move illegal in the
  GUI's.
- Promotions in uppercase, like `a7a8Q`, are read too.
- A command the engine ignores, as for an invalid FEN or an illegal move, gets an
  `info string` telling why, which the GUI keeps in its log. It used to go only to
  stderr.

### Measured
- Bench: 32168 (unchanged). No position of the bench has bishop and knight against a
  lone king, so no match was played.
- The mate: from 50 random positions of king, bishop and knight against king, the
  engine at 0.5 s a move mated Stockfish, defending at 0.1 s, in 49, in 29 moves on
  average and 43 at most. The other, `8/3K4/8/8/B7/8/N7/7k w`, ran into the 50-move
  rule, counted from the start. Without the bonus, 0.10.1 mated in 6 of the first 10.

## 0.10.1 - 2026-10-27

### Changed
- A new network of the same shape, `nets/net-005.bin`: trained on 90 million positions,
  30 million each of the games of 0.10.0, 0.9.2 and 0.9.1 against themselves, half of
  those of 0.10.0 and 0.9.2 starting from `popularpos_lichess_v3.epd`. Its output is
  still divided by 1.5.
- The attacks of bishops and rooks come from magic bitboards, one flat table for each,
  instead of ray by ray. The rays only build and check the tables.
- Internal: the tests share one search harness.

### Added
- The trainer's `validate` also tells how many times bigger a network's scores are
  than those of the data it gets.

### Measured
- Bench: 32168 (from 33554).
- Strength: +333 ± 59 Elo against 0.10.0 at 10+0.1, SPRT [0, 10] passed in 172 games
  (136 wins, 8 losses, 28 draws).
- The data, each network against the one before at 10+0.1, with the search of 0.10.0:
  30 million positions of 0.10.0 against net-003, +181 ± 43 in 226 games; 60 million,
  with those of 0.9.2, against 30, +83 ± 28 in 380; 90 million, with those of 0.9.1,
  against 60, +38 ± 18 in 756. Half the games from the book had gained +28.5 ± 16.6
  over random openings alone, while relabelling the endgames with the Syzygy tables
  lost 10.3 ± 12.8.
- Speed: the magic bitboards are about as fast as the rays on an M4: perft 1% slower,
  the search 2% faster, within the noise.
- Quantisation: rounding the weights moves net-005's output by up to 25 centipawns on
  the reference positions, against 7 for net-003: the steps of 1/64 of the output layer
  nearly all fall the same way for this network.

## 0.10.0 - 2026-10-25

### Added
- Principal variation search: the first move of a node gets the whole window, the
  others a null window, searched again only when they beat alpha.
- Aspiration windows: from depth 4, each iteration starts 25 centipawns around the
  score of the last one, and the side it falls out of opens wider each time.
- Reverse futility pruning: up to depth 7 off the PV, a static eval 80 centipawns per
  ply above beta fails high without searching.
- Futility pruning and late move pruning of the quiet moves that don't give check,
  near the horizon.
- Internal iterative reduction: from depth 4, a node without a move from the table
  gets a ply less.
- Static exchange evaluation: the quiescence skips the captures that lose material,
  the main search tries them after the quiet moves, and near the horizon prunes the
  moves that lose too much of it.

### Changed
- The static eval is computed once per node, and refined by the score of the table
  when its bound says it's closer to the real value.
- The table keeps two entries per slot, the deepest of the current search and the
  latest of the rest. Entries of earlier searches give way to the new ones, and a
  position stored again keeps its move when the new search has none. `Option<Move>`
  takes 2 bytes, so an entry is still 16.
- Null move pruning reduces `3 + depth / 3`, plus a ply for every 200 centipawns the
  eval is above beta, up to 3, and no longer runs on the PV.
- Late move reductions reduce a ply more off the PV.
- Moves come a stage at a time: the move of the table, the captures and promotions that
  don't lose material, the quiet moves, then the captures that do. The exchange of a
  capture only gets evaluated when its turn comes, and each stage only gets sorted
  when it starts. The quiet moves still get their keys as the node starts: with the
  history that the moves before them leave, the tree grew a third.
- The pruning decides before the move gets made: whether it gives check and whether
  it's legal come from the board as it is, so the moves that get pruned, two thirds of
  them, are never made. Each move's check is found once, and passed to its node.

### Measured
- Bench: 33554 (from 469750). At depth 10 the search visits 287457 nodes, against
  10410916 for 0.9.2.
- Speed: the stages, the pruning before making the moves and the check found once
  take 9% more nodes per second on the search bench at depth 16 (3.84 million against
  3.51), with the same tree.
- Strength: +470 ± 94 Elo against 0.9.2 at 10+0.1, SPRT [0, 10] passed in 160 games
  (141 wins, 1 loss, 18 draws).
- Before that, with a match runner of the session instead of `scripts/match.sh`, from
  balanced 8-ply random openings, each played with both colors:
  - +357 ± 49 Elo against 0.9.2 at 2+0.02, in 400 games (336 wins, 27 losses,
    37 draws)
  - before net-003, and while the search still had the check extension: +338 ± 45
    Elo against 0.9.0 at 2+0.02, in 400 games, and +390 ± 111 at 10+0.1, in 120
- Each change against the one before, with net-002, at 2+0.02, up to 600 games:
  PVS +54 ± 72 (only 52 games), RFP +70 ± 30 (SPRT passed), aspiration windows +20 ± 23, a check
  extension +16 ± 24 (taken out afterwards: it never measured better than neutral),
  futility and late move pruning +40 ± 23, the refined static
  eval +24 ± 24, SEE in the quiescence +84 ± 33 (SPRT passed), the table +111 ± 40
  (SPRT passed), the order of losing captures +4 ± 24, SEE pruning +24 ± 23, null
  move pruning -3 ± 24. Internal iterative reduction lost 97 ± 39 with the old table,
  which lost the move of every node that failed low, and taking it out of the final
  search loses 37 ± 24. An `improving` flag (the static eval against two plies
  before) for RFP, LMP and LMR lost 58 ± 29, and was reverted. The extra reduction
  off the PV was only measured together with it.

## 0.9.2 - 2026-10-24

### Changed
- A new network of the same shape, `nets/net-003.bin`: trained on 30 million positions
  of 0.9.1's games against itself, 30 passes. Its output is divided by 1.5, since it
  gives about 1.5 times the scores it learned from.

### Added
- `datagen --book <epd>`: every game starts from a random position of the book and 1
  or 2 random moves, instead of 8 or 9 random moves from the starting position.

### Measured
- Bench: 469750 (from 486750).
- Validation: a loss of 0.0549 on 1 million positions of 0.9.1's games it didn't
  train on, against 0.0617 for net-002.
- Strength: +177 ± 45 Elo against 0.9.1 at 10+0.1, SPRT [0, 10] passed in 238 games
  (155 wins, 43 losses, 40 draws).
- Against Stockfish 19 with `UCI_Elo` 2600, at 60+0.6 on `8moves_v3.pgn`: +76 ± 46
  Elo in 200 games (111 wins, 68 losses, 21 draws), about 2675 on Stockfish's scale,
  which was calibrated at 120+1 on the same book.
- Bishop and knight against a lone king evaluate at about +0.8, since 0.9.1 almost
  never won them: 0.4% of the 75 thousand such positions in its games.

## 0.9.1 - 2026-10-23

### Changed
- Move ordering sorts plain integers: every move packed with its key and its index into
  a `u64`, in a buffer the ordering keeps between nodes. `sort_by_cached_key` allocated
  pairs of key and index at every node, then moved the moves around to match them. Ties
  still keep the order of generation, so the search is the same.

### Measured
- Bench: 486750 (unchanged).
- Speed: 27% more nodes per second, and 21% less time to depth 11 on the search bench
  (2856 ms against 3628 ms). No match was played, since the search is the same.

## 0.9.0 - 2026-10-23

### Changed
- The evaluation is a neural network, `(768 -> 128)x2 -> 1` with SCReLU, instead of
  the piece-square tables: `nets/net-002.bin`, embedded in the binary. Trained with
  bullet on 25 million positions of 0.8.2's games against itself, 30 passes. Its
  output is halved, since it gives about twice the scores it learned from.
- The hidden layer of both sides' views gets updated move by move from the pieces
  that moved, on a stack next to the hashes of the line being searched.
- Dead positions are still draws, before the network.
- Internal: the root and null move pruning in their own files.

### Added
- `trainer/`, which trains the networks with bullet, and its `validate`, the loss of
  a network on positions it didn't train on. `scripts/prepare-data.sh` turns the
  output of `datagen` into bullet's shuffled binary format.

### Removed
- The piece-square tables.

### Measured
- Bench: 486750 (from 431809). At depth 10 the search visits 66% more nodes than
  0.8.2's, at the same speed.
- Validation: a loss of 0.0575 on 4.9 million positions from games it didn't train
  on, against 0.0606 for a network trained on 10 million.
- Strength: +235 ± 56 Elo against 0.8.2 at 10+0.1, SPRT [0, 10] passed in 202 games
  (154 wins, 35 losses, 13 draws).
- Mates against a lone king defended by Stockfish, within the fifty moves, from 10
  random positions each: all 10 with a rook, 4 with two bishops, and 1 with bishop
  and knight, as 0.8.2.

## 0.8.2 - 2026-10-22

### Added
- `runner-chess datagen <dir>`: games of the engine against itself, written as
  training data in bullet's text format, one file per thread (see `docs/nnue.md`).
  Every game opens with 8 or 9 random moves, every move is a search with a soft
  limit of 5000 nodes, and only quiet positions get written: not in check, with a
  quiet best move and no mate in sight. Games end by the rules or by adjudication.
  The same seed and number of threads play the same games again.
- A soft node limit for the search: no new iteration after that many nodes, so the
  score always comes from one that finished.
- `go infinite`: no deadline, and `bestmove` only after `stop`.
- The `Hash` option, from 1 to 65536 MB.
- `id name` has the version.

### Changed
- The table takes any size: the index scales the hash to the number of entries
  instead of taking its low bits, so `Hash 100` uses 100 MB instead of 64.

### Measured
- Bench: 431809 (from 429937): the same search, with other positions sharing a
  slot of the table. No match was played for that.
- Data generation: about 2600 positions per second on 10 threads, 65 bytes each,
  with 38% White wins, 21% draws and 41% Black wins.

## 0.8.1 - 2026-10-22

### Changed
- The history and the killers carry over from one search to the next, kept in the
  `Uci` next to the table: every `go` halves the history and clears the killers, and
  `ucinewgame` clears both.
- The quiescence generates only the captures, instead of every move to throw the
  quiet ones away.

### Fixed
- Captures and promotions are ordered by the material they win, then by the cheaper
  piece moving, and a promotion wins the new piece less the pawn. Promotions to a
  rook or a bishop, which a queen does better, come after every quiet move. Before,
  promotions tied with pawn captures by accident, so the order of the move generator
  decided between them, and underpromotions came before the killers.

### Measured
- Bench: 429937 (from 432470), from the order of the promotions. The history kept
  between searches doesn't show in it, since every position of the bench starts
  with a new one. With only the captures, the quiescence takes about 8% less time to
  the same depth.
- Strength: +25 ± 15 Elo against 0.8.0 at 10+0.1, SPRT [0, 10] passed in 1368 games
  (498 wins, 400 losses, 470 draws).

## 0.8.0 - 2026-10-21

### Added
- Late move reductions: quiet moves that come late in the order get searched a few
  plies shallower, with a null window just above alpha, and again at full depth and
  with the full window only when that beats alpha. The reduction is
  `0.99 + ln(depth) × ln(move index) / 3.14` plies, rounded, up to two plies less
  with a good history and up to two more with a bad one, and the child always keeps
  at least a ply. Never at the root, below depth 3, for the first 5 moves of a node,
  for captures, promotions and killers, or when in check or giving check.

### Measured
- Bench: 432470 (from 954219): 55% fewer nodes at depth 6, and 86% fewer at depth 10,
  where the search bench went from 8.0 s to 1.2 s, at about 10% fewer nodes per
  second.
- Strength: +100 ± 31 Elo against 0.7.0 at 10+0.1, SPRT [0, 10] passed in 338 games
  (167 wins, 72 losses, 99 draws).

## 0.7.0 - 2026-10-20

### Added
- Killer moves: the last two quiet moves that caused a beta cutoff at each ply come
  right after the captures.
- History heuristic for the other quiet moves: a bonus for the one that caused a
  cutoff, a penalty for those tried before it, kept bounded by a gravity formula.
- The search runs in its own thread, so `stop` ends it, `isready` gets answered
  during it, and `quit` or the end of the input stop it before exiting.

### Changed
- Score margins saturate at infinity instead of overflowing.
- The non-regression SPRT of `scripts/match.sh` tests [-10, 0] instead of [-5, 0].
- Internal: the window, depth and ply of a node travel together (`NodeInfo`), and
  draw detection and move ordering live in their own files.

### Measured
- Bench: 954219 (from 1204565): 21% fewer nodes to the same depth.
- Strength: +128 ± 33 Elo against 0.6.0 at 10+0.1, SPRT [0, 10] passed in 260 games
  (143 wins, 51 losses, 66 draws).
- Absolute strength, against Stockfish with `UCI_Elo` 2400 at 10+0.1: 38 wins, 56
  losses and 6 draws in 100 games (-63 ± 68), about 2340 on that scale.

## 0.6.0 - 2026-10-18

### Added
- Null move pruning: when the static eval is already above beta, a search after
  passing the turn, reduced by `2 + depth / 4` plies, can cut the node. Not in check,
  not twice in a row, not without pieces besides pawns, and not when the table says
  the node fails low. Mates found that way aren't trusted.

### Changed
- The probe of the transposition table and its cutoff became separate steps, so the
  null move can use the entry too.

### Measured
- Bench: 1204565 (from 2495104): 52% fewer nodes to the same depth.
- Strength: +84 ± 30 Elo against 0.5.1 at 10+0.1, SPRT [0, 10] passed in 408 games
  (201 wins, 104 losses, 103 draws).

## 0.5.1 - 2026-10-18

### Fixed
- The table no longer cuts at positions that already appeared in the game or the
  line being searched. Its entries could come from before a repetition through them
  was possible, which made the engine walk into threefold repetitions it thought it
  was winning: in 82 repetition draws of 0.5.0 against a development version, the
  side allowing the repetition thought it was better in 43.

### Added
- `scripts/match.sh --non-regression`, an SPRT for changes not meant to gain.

### Measured
- Bench: 2495104 (unchanged: no bench position has a game behind it).
- Strength: about +33 ± 17 Elo against 0.5.0 at 5+0.05, after about 600 games of a
  non-regression SPRT, stopped before it finished.

## 0.5.0 - 2026-10-16

### Added
- A transposition table of 64 MB, always replacing: exact scores and bounds cut
  the search where the stored depth is enough, and the stored move is tried first
  everywhere. Mate scores get stored relative to the node and restored relative to
  the root. Interrupted searches store nothing.

### Measured
- Bench: 2495104 (from 9352583): 73% fewer nodes to the same depth. At depth 8 the
  search bench went from 66.9 s to 10.6 s.
- Strength: +234 ± 45 Elo against 0.4.1 at 10+0.1, SPRT [0, 10] passed in 194 games
  (130 wins, 16 losses, 48 draws).

## 0.4.1 - 2026-10-16

### Changed
- The move lists start with room for 64 moves, which avoids most reallocations.
- Rust edition 2024.

### Fixed
- The `info` line of an interrupted iteration says `lowerbound`, since its score
  only counts the moves searched before the stop.

### Measured
- Bench: 9352583 (unchanged), with 19% more nodes per second.
- Strength: -11 ± 22 Elo against 0.4.0 at 5+0.05 over 760 games, so no measurable
  gain from the speed: the average depth reached only went from 6.31 to 6.34.
- Absolute strength, measured around this version against Stockfish limited with
  `UCI_Elo`: 91 wins and 9 losses against 1500 (+402 ± 128), and 61 wins, 35 losses
  and 4 draws against 1900 (+92 ± 67), about 1990 on that scale.

## 0.4.0 - 2026-10-15

### Added
- Iterative deepening, with the best move of each iteration searched first in the
  next, and an `info` line per depth.
- Time control for `wtime`, `btime`, `winc`, `binc`, `movestogo`, `movetime` and
  `nodes`: no new iteration after a soft limit, and a stop in the middle of one at a
  hard limit, short of the clock. The first iteration always finishes, and an
  interrupted one still gives its best move when it found one.

### Measured
- Bench: 9352583 (from 10995543).
- Strength: +137 ± 81 Elo against 0.3.1 at 120+1, about +85 without the forfeited
  games.

## 0.3.1 - 2026-10-14

### Added
- Draws by insufficient material: positions where no sequence of moves can end in
  mate are scored as draws.

### Measured
- Bench: 10995543 (unchanged). No measurable change in strength against 0.3.0.

## 0.3.0 - 2026-10-14

### Added
- Zobrist hashing with the Polyglot keys, updated incrementally on every move. The
  en passant square is only recorded when a pawn can take.
- Draws by threefold repetition and by the fifty-move rule inside the search. A
  repetition inside the search counts at once, one with the game only on the third
  time; a mate on the hundredth ply still counts as mate.
- `bench search`, the search benchmark.

### Changed
- A `Score` type for centipawns and mate distances, and the search split into its
  own module.

### Measured
- Bench: 10995543.

## 0.2.0 - 2026-10-12

### Added
- Quiescence search: captures until the position is quiet, and every evasion when in
  check.

## 0.1.0 - 2026-10-12

### Added
- Board with bitboards and a mailbox, FEN parsing and writing with sanity checks.
- Legal move generation, verified against the reference perft results, and
  `bench`, the perft benchmark.
- Evaluation by material and piece-square tables, blended between the middlegame
  and the endgame by the material left.
- Fixed-depth alpha-beta negamax.
- The UCI protocol: `uci`, `isready`, `ucinewgame`, `position`, `go`, `go perft`,
  `debug`, `d` and `quit`.
- `scripts/build-engine.sh` and `scripts/match.sh` to build tagged versions and play
  them against each other with fastchess.

## Tried and left out

What didn't make it, measured or not, so that it isn't tried again blindly.

### Speed, on the same tree

These keep the nodes of the bench, so `hyperfine` on `bench search 17` decides them.

- **Accumulators updated lazily**, only when an evaluation asks for them: just 5.3% of
  the updates got skipped, as nearly every node evaluates, quiescence always, and the
  bookkeeping cost as much as it saved.
  Again with the table in quiescence, where a cut could skip them: 2.4% slower on the
  M4, 2.6% on Zen 4 and 6.0% on Graviton4, to depth 16 on 600 positions of the ruler
  (`engines/tools/ttd.py`). In `engines/tools/patches/lazy-accumulators.patch`.
- **The evaluation after the table's cut in quiescence**, to skip it where the table
  cuts: 5% slower on the M4, and 1.7% on Zen 4 and 1.9% on Graviton4 with the table on
  huge pages. The evaluation is what gives the prefetch time to arrive, and waiting for
  the memory costs more than the evaluations saved. With the accumulators updated
  lazily nothing is left in between, and it is 10 to 12% slower on all three. A static
  evaluation stored in the table would have to pay for this order.
- **The best move picked one at a time** instead of sorting the list of moves: 10.6%
  slower. The nodes that don't cut go through all their moves, the ones pruned too,
  and picking each of them goes through the rest.
- **Captures and quiet moves told apart by bitboard masks** in the generator, instead
  of looking up the board for each target square: +0.6%, noise.
- **The second exchange evaluation skipped** for the captures that the move picker
  already found not to lose material: neutral, as `see` returns early for them.
- **The 16-bit products of the output layer** with 128 neurons: -0.4%, noise, when the
  output layer was 5% of the time. With 256 neurons it is 18%, and they won 2%, in
  1.4.0.
- **64-bit sums in the output layer**, against the overflow of 256 neurons: the
  output layer took 45% of the time, and the search was 40% slower, as 64-bit lanes
  only take 2 values at once. Each half summing in 32 bits fits, and is as fast.
- **Moves generated only after the table move**, when it doesn't cut: not tried. At
  depth 17 of the bench, 79% of the nodes are quiescence, and the table move alone cuts
  only 11.8% of the others, so it would save about 2%, against a check of the table
  move without the list of moves, and the order of the quiet moves changing where it
  doesn't cut. Their keys taken as their stage comes, with the history the moves
  before them left, had grown the tree by a third.
- **The output bucket kept in the board**: not tried. Counting the pieces is two
  instructions an evaluation, against updating it on every capture.
- **The network on the GPU**: not tried. An evaluation takes about 25 ns on the CPU,
  a round trip to the GPU tens of microseconds, and alpha-beta can't batch them: each
  evaluation decides what gets searched next.
- **Check status stored in the board**, recalculated at the end of every move: the
  same nodes, but 9% slower perft and 2% slower search, since every board pays for
  it, illegal ones and nodes the table cuts included. Worth it once checks get
  computed incrementally (the moved piece and the lines it opens) and the move
  generator uses them, for evasions and pins.
- **Legality from pins**: the pinned pieces computed once per node, so only king
  moves, en passant, moves out of check and pinned pieces need the full check. The
  same nodes, with 24% faster perft but 2 to 4.5% slower search, in four variants:
  most nodes cut after one to three moves, so the setup of each node costs more than
  the checks it saves. In 1.2.1 they came back with the checks: the pieces that would
  uncover one and the squares that give one, worked out once per node, also replace
  making each move to test its legality, and the search got 7% faster.

### Search

- **`improving` in reverse futility pruning and late move reductions**, as in late
  move pruning: -2.6 ± 15.6 Elo against 1.4.0 with the reductions of 1.5.0, in 678
  games. In late move pruning alone it won 8.7, in 1.5.0. In all three, with 0.10.0,
  it had lost 58 ± 29.
- **Check extension**, searching a ply deeper after a move that gives check: -10 ±
  15 Elo against 0.8.0 after about 1350 games, so neutral at best. LMR already
  leaves those moves unreduced.
- **Root moves ordered by the score of the previous iteration**, instead of only
  bringing the best one to the front: neutral, 0 ± 25 Elo after more than 1000 games.
  It only matters when an iteration gets interrupted or the best move changes in the
  middle of one. Worth trying again with PVS, LMR and a time control based on the
  stability of the best move.
- **Root moves ordered by the nodes each took**: neutral against 1.0.1, +4.4 ± 14.3 Elo
  counting only the last search of each move, -4.7 ± 12.7 adding them up.

- **A much shallower search keeping the deeper entry of its position**, giving it only
  its move, without the table in quiescence: +5.1 ± 10.0 Elo against 1.10.0 in 1220
  games, noise. The rule fires in about 1% of the stores of a position already there.
  It went in with the table in quiescence, whose entries of depth 0 it holds back.
- **Delta pruning in quiescence**, skipping a capture when the static evaluation, the
  piece taken and a margin stay under alpha: with a margin of 500, +1.4 ± 13.3 Elo
  against 1.10.0 in 760 games, where the same search without it got +26.2 ± 12.6 and
  +16.6 ± 9.9. With 200 the error on the ruler went from 77 to 81. `best` has to rise
  to the bound of the capture skipped, or the table stores an upper bound too low. In
  `engines/tools/patches/delta-pruning.patch`.

### The network and its data

- **256 neurons with `wdl = 0.75`**: lost to the 128 of net-006, by 66 Elo while the
  output layer summed in 64 bits, and by about 60 at 8% slower. It predicted the
  results better and the scores of the searches worse; with `wdl = 0.5` it won by 69,
  as net-007. `wdl = 0.25` predicts the results worse than net-006 (see `docs/nnue.md`).
- **Endgames relabelled by the Syzygy tables**: -10.3 ± 12.8 Elo. The network learned
  wins of perfect play that the engine can't convert.
- **Nodes for `datagen` by how sure the search is**, as the clock does: the soft limit
  of 5000 nodes times `(1.5 - share) x 1.35` from depth 5, 6 or 7. On 10,000 positions
  of 1.5.0, against searches of a million nodes, its labels erred by 3.39 points of
  win probability at 9,800 nodes a position, where a fixed limit gives 3.38 at 9,600:
  more nodes for the same labels. Two moves as good make the best move unsure, but not
  the score. The fixed limits: 3.86 at 3,600 nodes, 3.50 at 7,000 (the soft 5,000 of
  `datagen`) and 3.21 at 13,500. On the local branch `exp/node-budget`, with a `label`
  command that prints the labels of `datagen` for a file of positions.
- **Evaluation terms** (bishop pair, doubled, isolated and passed pawns, pawn shield
  and open files next to the king): +75 ± 28 Elo against 0.5.0 at 10+0.1, SPRT [0, 10]
  passed in 456 games. Kept out on purpose: the plan is to see how far search goes
  with a minimal evaluation, then move to NNUE. Saved in a git stash.
