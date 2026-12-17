# Decoder fast paths

How `decompressor::core` regenerates blocks at speed: SIMD dispatch, the
bit readers, the Huffman and sequence loops, the copies, and the output
paths. Every fast path decodes exactly the bits the reference decoder
(zstd 1.6.0) reads, in the same order, so it accepts and rejects the same
streams as the straightforward port it replaced; only refill timing and
copy granularity differ. The crate stays `forbid(unsafe_code)`: bounds are
checked, and the code is shaped so the compiler can drop most of the
checks (see [index masks](#index-masks)).

## Dispatch

```mermaid
sequenceDiagram
    participant D as Decompressor (Backend)
    participant S as Stream
    participant F as FrameDecoder
    participant B as BlockDecoder::decode
    participant H as HuffmanTable::decode_streams
    participant Q as SequenceTables::execute
    D->>S: Stream::new(config, backend)
    S->>F: decode_block(backend, ...)
    F->>B: decode(backend, ...)
    alt raw / RLE block
        B->>B: copy_from_slice / fill
    else compressed block
        B->>B: MatchCopy from backend.has_fast_shuffle()
        B->>B: fearless_simd::dispatch!(backend.block_decode_level(), simd => ...)
        B->>H: #[simd] HuffmanTable::read_on: a tree description
        B->>H: #[simd] kernel: literals
        B->>Q: #[simd] kernel: sequences
    end
```

`Backend` (public, `src/backend.rs`) wraps a `fearless_simd::Level`
detected once when the decoder is built (`DecompressorBuilder::with_backend`
overrides it). `BlockDecoder::decode` dispatches once per compressed
block. The two hot loops are separate `#[fearless_simd_macros::simd]`
functions: each is compiled per level with that level's target features
(on AVX2 that includes BMI2, so bit reads use `shrx`/`bzhi`), and keeping
them apart keeps each loop's register allocation independent.
`HuffmanTable::read_on`, which reads a block's tree description, is a
third one, for the same features (see
[Huffman literals](#huffman-literals)).
`MatchCopy::Shuffle` is chosen on levels with a native byte shuffle
(SSSE3 and up, NEON, WASM SIMD); `sse2` and `fallback` use
`MatchCopy::Scalar`.

`Backend::block_decode_level` runs the block loops of an AVX-512 backend
with AVX2's features. The loops are scalar apart from 16- and 32-byte
copies, which AVX2 already has; with AVX-512's cheap gathers the compiler
vectorized the four Huffman streams' independent lookups across lanes
(`vpgatherdd`, `vpsllvq`, lane extracts), lengthening every stream's chain:
a pair loop written as the reference's took 101.8 µs on Alice level 1
compiled for AVX-512 against 87.2 µs for AVX2 (Ryzen 9 7950X).

That choice cannot hold where AVX-512 is in the compile-time baseline
(`-C target-cpu=native` on Zen 4 or Ice Lake and later, as lzbench
builds): `fearless_simd::dispatch!` promotes every level to `Avx512`
there (`Level::__dispatch_target`), and target features can only be added,
so the block loops always see AVX-512. `HuffmanTable::decode_streams` and
`decode_streams_shared` therefore also ask their own feature context
(`lockstep`, folded per backend) and, given AVX-512, run the fixed-buffer
pair loop written so that the compiler cannot vectorize it
(`pair_rounds_lockstep`, see [Huffman literals](#huffman-literals)): its
table rows are read with atomic loads, which are ordinary loads that no
gather may replace, and each refill ends a basic block.

## Bit readers

```mermaid
classDiagram
    class BitContainer {
        container: u64
        avail: u32
        pos: usize
        +new(src) Option
        +look(n) / look_nonzero(n) / read(n) / skip(n)
        +reload_fast(src)
        +reload(src) bool
        +reload_in_line(src) bool
        +overflowed() bool
        +is_exhausted() bool
    }
    class Sentinel {
        bits: u64
        pos: usize
        +from_container(BitContainer, src, start)
        +into_container(src, start) BitContainer
        +reload_within(src, limit)
        +peek(shift) / skip(n)
    }
    BitContainer <--> Sentinel : Huffman fast loops
```

- **`BitContainer`** keeps the eight bytes at `pos` and the count
  `avail` of unread low bits. `look` subtracts the requested width, shifts
  and masks; a zero-width read returns zero. A full refill while `pos >= 8`
  moves back by `(64 - avail) / 8` bytes. Near the start, the cautious
  refill is cold and takes the container by value so the hot loop can keep
  it in registers. At `pos == 0` it returns directly without that cold
  call. `reload_in_line` is the same refill, with the same answer, and
  nothing out of line, for the sequence loops (see
  [Sequences](#sequences)) and the Huffman weights (see
  [Huffman literals](#huffman-literals)). Valid exhaustion is `pos == 0 && avail == 0`; overreading wraps
  `avail` above 64 and refills preserve that overflow until validation
  rejects it. The Huffman weight decoder checks the same overflow state.
- **`Sentinel`** is the reference's fast-loop stream
  (`HUF_DecompressFastArgs`): unread bits at the top, a `1` below them
  shifted up with every read, so the consumed count is the sentinel's
  position (`trailing_zeros`) and a lookup is one shift. Positions index
  the buffer holding all four streams. `reload_within(src, limit)` refills
  at the position clamped to `limit`, the last in-bounds one: the fast
  loops' round counts keep every position below it, so the clamp never
  changes a value, but it replaces a bounds-checked load and its fallback
  branch with a compare and a `cmov`. Each stream keeps its own position
  and output count, so its tail takes over where its fast rounds ended.
  Pair rounds may refill across a later stream's start within the common
  input allocation. `into_container` moves back to that stream's first
  byte and subtracts prefix bits from `avail`, preserving both exact
  exhaustion and overread errors before the stream-local tail runs.

## Huffman literals

```mermaid
flowchart TD
    Read["HuffmanTable::read_on, compiled for the SIMD level: weights 4 per refill, rows filled by weight in runs"] --> Kind{four streams?}
    Kind -->|no| Tail1[decode_tail: HUF_decodeStreamX1]
    Kind -->|yes| Open[open four BitContainers]
    Open --> Fast{every pos >= 8?}
    Fast -->|no| Tails
    Fast -->|yes| Sel{prefers_pairs: HUF_selectDecoder}
    Sel -->|X1| Copy{lockstep copy of the rows: built on first use by an owned table, or before a table was shared?}
    Copy -->|yes| Single[single_rounds_lockstep: four streams step by step, 5 symbols per stream per round, 4 if 12-bit tree]
    Copy -->|no, shared table| SingleSeq[single_rounds: one stream's round after another]
    Sel -->|X2, tree up to 11 bits| Fixed{buffer of FIXED_OUT bytes?}
    Fixed -->|yes| Avx{AVX-512 features?}
    Avx -->|no| PairsFixed[build_pairs if stale; pair_rounds_fixed: one masked position per stream, streams 1-3 interleaved, stream 4 with the refills]
    Avx -->|yes| PairsSerial[build_pairs if stale; pair_rounds_lockstep: four streams step by step, atomic row loads, positions parked, each refill behind a branch]
    Fixed -->|no| Pairs[build_pairs if stale; pair_rounds: per-round windows, streams 1-3 interleaved, then stream 4]
    Single -. one WriteAhead step per round .-> Ahead[prefetchw: next block's output]
    SingleSeq -. one WriteAhead step per round .-> Ahead
    SingleSeq --> Back
    PairsFixed -. one WriteAhead step per round .-> Ahead
    PairsSerial -. one WriteAhead step per round .-> Ahead
    PairsFixed --> Back
    PairsSerial --> Back
    Single --> Back[Sentinels back to containers]
    Pairs --> Back
    Back --> Tails[decode_tail per stream: exact end check]
    Tail1 --> Verdict{exact?}
    Tails --> Verdict
    Verdict -->|no| Reference["decode_as_reference (cold, out of line): huffman::reference"]
```

- Single rows are built for 12-bit lookups whatever the tree depth (each
  code's rows repeated `1 << (12 - log)` times), so lookups need no mask.
  A row packs the code length in its low byte and the symbol in its high
  byte (`HUF_DEltX1`), so a `Sentinel` shift by the whole row (`shlx`
  masks to six bits) consumes the code. `HuffmanTable::fill`
  counting-sorts the symbols by weight and writes each weight's runs, all
  of one length and aligned to it, with fixed-size stores
  (`fill_runs::<1|2|4|8>`, 16-row chunks beyond), as
  `HUF_readDTableX1_wksp` does; weight streams decode four symbols per
  refill while a whole word can be refilled, then follow the reference's
  per-symbol overflow tail. Reading a tree costs about 35% fewer
  instructions than the per-symbol fill, with far fewer mispredictions.
- A block reads its description through `HuffmanTable::read_on`, a
  `#[simd]` function of its own into which `read_in_line`, `fill`,
  `fse::decode_weights` and `FseTable::from_distribution` are inlined, so
  that they are compiled for the level's instruction set: `shrx` and
  `bzhi` for the weights' bit reads, `lzcnt` for the table's transitions,
  32-byte stores for the rows. `HuffmanTable::read` is the same body at
  the baseline, for a dictionary's table, which is read once. Two more
  things in `decode_weights` count for small frames, whose description is
  a few dozen bytes:
  - Its refills are `BitContainer::reload_in_line`. A weight stream of 50
    bytes is within a word of its start for a good half of the
    four-symbol loop's refills, and `reload` calls `reload_tail` for each
    of those: 12 calls a description on the records below.
  - The loop after it holds the two states by name and swaps them after
    each symbol. As an array indexed by the turn they lived in memory
    (LLVM does not split an aggregate indexed by a variable).

  On a thousand 120-byte records, each its own level-3 frame with its own
  description (i9-13900K, AVX2, 2026-12-15): 7546 instructions a
  description where `read`, `decode_weights` and `reload_tail` took 9389
  (the reference's `HUF_readDTableX1_wksp`, `HUF_readStats`,
  `FSE_decompress_wksp` and `FSE_buildDTable`: 7908), and the thousand
  frames decode in 1207 us where they took 1300 (zstd 1.6.0: 1190).
  Larger inputs, one description to a block of 128 KiB, are unchanged.
- `single_rounds` splits the four output segments once and walks them as
  fixed-size chunks (`windows`, `single_round`), storing each stream's
  five (or four) symbols straight into its chunk, with no per-stream window
  check and no array gathered on the stack: 176 instructions per 20
  symbols against the reference's 163. It decodes one stream's whole round
  after another and leaves it to the processor to overlap the four
  rounds, about 170 instructions with most of them waiting on a lookup
  chain: more than the schedulers hold, so it retires 2.4 instructions
  per cycle where the reference's assembly loop, which takes a symbol
  from each stream in turn, retires 2.9 (silesia.tar level 1,
  2026-11-12: 66-74M cycles per decode against 53M for about the same
  160M instructions). It now serves only shared tables that were not
  prepared for the lockstep loop.
- `single_rounds_lockstep` decodes the same rounds with the four streams
  step by step: the streams refill, then each step looks one symbol up in
  every stream. Written over the plain rows, the compiler packs the four
  containers into a vector register (`vpsllvq` for the shifts with the
  rows inserted lane by lane, `vpopcntq`, `vpminuq` and a `vpgatherqq`
  for the refills), and the loop ran 2.4 times slower. Three things keep
  it scalar, each of which measured necessary:
  - the rows are read from `LockstepRows`, a copy of the single rows
    behind `AtomicU16` loads (`HuffmanTable::build_lockstep`, 8 KiB,
    copied on a table's first lockstep decode and by `build_shared` for a
    table that is then shared). An atomic load is an ordinary load on
    every target and one the compiler may not turn into a gather. Every
    other reader keeps the plain rows;
  - each refill ends a basic block: `Sentinel::reload_parked` tests with a
    branch that the word lies inside the input. The clamped refill never
    fails, the compiler knows it, and four of them in one block became a
    gather;
  - each half of a lookup step ends a basic block too, with a test of a
    row it just read: a row without bits belongs to no complete tree, and
    the section is then invalid (`None`). Two streams per block are too
    few for the compiler to pack.

  The stream positions, needed once a round, are `bits::Parked`: values
  read and written with atomic accesses, which are therefore never
  candidates for a register and leave the registers to the containers,
  whose chains of dependent lookups bound the loop. The round's four
  windows are cut after the refill for the same reason.
- The fast loops count the rounds every stream can afford up front (each
  refill moves back at most seven bytes; outputs need room for the round's
  stores), run them without per-stream tests, then recount. Single rounds
  remain within each input stream. Pair rounds use the common input bounds;
  conversion back to stream-local containers restores strict end checks.
- Pair rows (`HUF_DEltX2`) use 11-bit lookups
  (`HUF_DECODER_FAST_TABLELOG`): 2048 rows, half the size and build cost
  of 12-bit ones, a row pairing the code at the top of its index with the
  next only when both fit in 11 bits. A `PairRow` packs the bit count
  (byte 0, so a whole-row shift consumes them), the symbols (bits 8-23)
  and the symbol count (the top two bits, read with one shift and no
  mask). `pair_rounds` does five lookups per stream per refill (55 bits),
  as the reference's fast loop does; each stores two bytes into a 14-byte
  window of the stream's segment, and the count's range (at most 3) lets
  the compiler prove the five stores stay inside it without a mask or
  per-store checks. The output is split into four non-overlapping segments
  once; every round takes a 14-byte window inside each segment. The first
  three streams interleave their five lookups, exposing three independent
  lookup chains to the processor. The fourth stream then decodes its five
  lookups separately, limiting the live state during the interleaved work.
  Refill positions and each segment's window offsets are clamped to their
  last in-bounds values, which the round counts never pass. Rounds are
  limited to `(end - op - 4) / 10` per stream. Trees of 12 bits, which the reference accepts but
  never writes, build no pair rows and decode with the single loop. Pair
  rows are rebuilt only after a new tree, and a test checks every row of
  trees of every depth against the definition.
- `pair_rounds_fixed` is the reference's register layout: each stream
  keeps only its container and one output position live, where a window
  costs a base and an offset. Large four-stream sections (at least
  `FIXED_MIN`, 4 KiB) decode into a literal buffer of at least
  `FIXED_OUT` (`BLOCK_SIZE_MAX + PAIR_WINDOW`) bytes, which
  `decode_streams` receives with the section size; smaller sections keep a
  buffer of their own size, so small frames zero nothing more. Each round
  masks the four positions to `BLOCK_SIZE_MAX - 1` (no section position
  exceeds it) and advances them by at most three per lookup by the count's
  type, so every two-byte store provably lands inside the array with no
  check; the round counts still keep each stream inside its own segment.
  As in the reference, the fourth stream's lookups interleave with the four
  refills and its position ends the inner loop (`op4 < olimit`, with
  `olimit` five symbols per affordable round), so no round counter is
  live. On Alice level 1 the round executes 242 instructions instead of
  295 (the reference: 221), and decoding takes 2.6% less time.
- `pair_rounds_lockstep` replaces `pair_rounds_fixed` in AVX-512 feature
  contexts. Given AVX-512, LLVM's SLP vectorizer packs a lockstep loop's
  four branch-free containers into one `ymm` register: one `vpsrlq` makes
  four lookup indices, `vpgatherqd` loads four rows, `vpsllvq` consumes
  them, every row is extracted again for its scalar store, and the four
  refills become a `vpgatherqq`. That runs the four streams as one
  dependency chain through the gathers. The pair rows are therefore
  `PairTable` slots read with `AtomicU32` loads, which no gather may
  replace (the table is built through exclusive references, as plain
  words), each refill ends a basic block (`Sentinel::reload_parked`),
  and the stream positions are `Parked` in memory, as in
  `single_rounds_lockstep`. The loop then takes one pair from each stream
  per step, as the reference's assembly does: 9 instructions per lookup
  (index, row, symbols, shift, count and the store) against the
  assembly's 9.75, with the four containers and the four output
  positions in registers.

  ```mermaid
  sequenceDiagram
      participant L as pair_rounds_lockstep
      participant T as PairTable (AtomicU32 rows)
      participant P as Parked positions x4
      participant O as literal buffer
      loop every affordable round
          loop 5 lookups
              L->>T: row(container >> 53) for streams 1, 2, 3, 4
              L->>O: two bytes at each stream's masked position
              L->>L: shift each container, advance each position by the count
          end
          L->>L: WriteAhead::step
          loop streams 1 to 4, each in its own basic block
              L->>P: position -= consumed bytes
              L->>L: container = word at position, or leave the loop
          end
      end
  ```

  Before 2026-11-12 the AVX-512 loop was three and one
  (`pair_rounds_serial`): streams 1-3 interleaved, stream 2's refill
  behind a branch, then stream 4 in a block of its own, so that no block
  held four like chains; one stream's round then ran alone, on x-ray
  (1 MiB, level 1) 3.25M cycles per decode against 2.55M for the
  assembly loop. Measured on silesia.tar and its parts through
  `mzstd_decompress` (lzbench build, best of 1500-2000 decodes in each of
  four or five interleaved rounds, ratio to zstd 1.5.7), the two lockstep
  loops took x-ray from 0.770 to 0.829, dickens (2 MiB) from 0.930 to
  0.948, samba (1 MiB) from 0.974 to 0.994 and the whole archive at
  level 1 from 0.939-0.955 to 0.950-0.968; the pair loop alone gave
  x-ray 0.812, dickens 0.940 and samba 0.990. In a build without AVX-512
  (`RUST_TARGET_CPU=x86-64-v3`) the lockstep pair loop measured the same
  as `pair_rounds_fixed` (level 1 0.934 against 0.930, x-ray 0.774
  against 0.780), so those builds keep the loop they had.
  Measured and rejected (2026-11-12): the lockstep pair loop with its
  refills clamped and joined by `&` (two containers went through the
  stack every round: no faster than three and one); the output positions
  parked across the refill as well (one container still spilled, no
  gain); the row's fields read with three narrow atomic loads instead of
  shifts of one word, as the assembly does (in a stand-alone loop 0.68 ns
  per lookup against 0.63); and a rotating order of the old loop in
  which every phase is three streams wide (0.921 at level 1 against
  0.947). In that stand-alone loop the packed-word lockstep order takes
  about 3.0 cycles per lookup: the integer schedulers fill with waiting
  shifts and loads (`de_dis_dispatch_token_stalls2.int_sch*`, 0.4 stalled
  cycles per lookup), so it is the lookup chains that bound it, not the
  instruction count.
  Measured and rejected on 2026-11-08, before the atomic rows: four
  streams interleaved with every refill behind a branch, or with
  branch-free refills in a rotated loop (both vectorized again, 1.6-2x
  slower), two pairs of streams (3.55M), and a pair row whose symbols sit
  in the low 16 bits with the bit count rotated into place (`rorx`; LLVM
  emits `mov` and `shr` for it, no fewer instructions).
- A code of `b` bits fills a run of `1 << (11 - b)` pair rows whose `j`th
  row continues with the code at row `j << b`, the same series for every
  code of that length (the reference's `HUF_fillDTableX2Level2` per rank).
  The first run of each length is built from the single rows; later runs
  of that length copy it with one add per row that swaps in their own
  first symbol.
- Selected pair streams continue with four pair lookups per refill while
  the remaining output has an 11-byte window. Every stream then finishes
  with the single-symbol table in the cautious loop and must be consumed
  exactly; pair decoding never decides how a stream ends. A section that
  fails that check is decoded again by the scalar port of the reference
  (`huffman::reference`, see
  [Huffman stream ends](decompressor.md#huffman-stream-ends)), whose
  verdict stands. It is `#[cold]` and `#[inline(never)]`, and only error
  paths reach it, so the loops above and the sections they accept are
  unchanged; the hot path's choice of pair loops (`prefers_pairs` over the
  streams' size) is independent of the reference's decoder type, which
  only the port uses.
- The loops reach a table through `TableAccess`: the decoder's own table
  (`&mut HuffmanTable`, `decode_streams`) builds its pair rows on first
  use, a dictionary's shared table (`&HuffmanTable`,
  `decode_streams_shared`) only uses rows built when the dictionary was
  parsed. Both are monomorphized, so the own-table path compiles as before.

## Sequences

```mermaid
flowchart TD
    Header[read_header_on: count and per-symbol modes] --> Mode{table mode}
    Mode -->|Basic| Static[borrow static predefined rows]
    Mode -->|RLE or Compressed| Custom[allocate or rebuild private rows]
    Mode -->|Repeat| Reuse[reuse static, private or dictionary rows]
    Static --> Init[initial states, reload]
    Custom --> Init
    Reuse --> Init
    Init --> Next{sequences left?}
    Next -->|"16 or more, and none of the last 8 was declined"| Stretch[Executor::run_stretch: decode and execute, to the block's last sequence]
    Stretch -->|zero repeat offset| EOff[Offset]
    Stretch -->|literals overrun| ELit[LiteralsOverrun]
    Stretch -->|"a sequence the wildcopies decline; the next 8 sequences one at a time"| Here
    Stretch -->|"none left before the last"| Next
    Next -->|"fewer, after a declined one, or the last"| Dec[SequenceDecoder::decode: ZSTD_decodeSequence]
    Dec -->|zero repeat offset| EOff
    Dec --> Here{"Executor::execute_here: match inside the dictionary, 32 bytes short of its end, with room for the overlength?"}
    Here -->|yes| DictWild[copy_from_dictionary: wildcopy literals; wildcopy the match from the dictionary]
    DictWild --> Next
    Here -->|no| End{"copy_at_the_end: a fixed output, the sequence ends within 32 bytes of its end, and the match does not overlap what it writes?"}
    End -->|yes| Short[copy_short: literals and match, exactly, in line]
    Short --> Next
    End -->|no| Exe[Executor::execute: ZSTD_execSequence]
    Exe -->|literals overrun| ELit
    Exe -->|match_end + 32 <= out.len| Wild[offset check; wildcopy literals; wildcopy match]
    Exe -->|"else, GROW = false"| Exact[execute_exactly, cold: BlockSize / Offset / OutputFull; exact copies]
    Exe -->|"else, GROW = true"| Cold[leave the loop with the sequence: append, grow or execute_exactly, then resume]
    Wild --> Next
    Exact --> Next
    Cold --> Next
    Next -->|no| End{bitstream exhausted?}
    End -->|no| ESeq[SequenceStream]
    End -->|yes| Last[copy remaining literals; save repeat offsets]
```

- `SeqTable` rows are `ZSTD_seqSymbol`: baseline, next-state base,
  extra-bit and state-bit counts. Both counts are a `BitCount`, a
  32-variant `#[repr(u8)]` enum: its range reaches the compiler with every
  load, so reads by these counts need no `& 63` before the `bzhi` or shift.
  Constructing a count uses an exhaustive match, which compiles to range
  masking without the memory lookup that indexing an array of enum variants
  required. The sequence loop still holds references to rows and reads
  fields as needed: the next-state base and bit count are read at the state
  update, not copied into locals with the rest of the row. zstd 1.6.0's
  x86-64 `ZSTD_decodeSequence` took the same shape, which is the whole of
  its decompression gain over 1.5.7 on this host: one silesia.tar decode
  under callgrind ran 6.1% fewer instructions in
  `ZSTD_decompressSequences` at level 1 (1300.8M to 1221.6M) and 6.2% at
  level 19, a 1.5.7 build with only that change matched 1.6.0 to 0.03%,
  and 1.6.0's `bitstream.h` and `size_t` wildcopy changed nothing. The
  same experiment on mzstd (2026-11-24, `x86-64-v3`): copying the six
  fields up front as 1.5.7 does costs 4.4% more instructions in
  `SequenceTables::execute` at level 1 (1383.5M to 1447.0M) and 4.3% at
  level 19, so there was nothing to port.
- Basic sequence modes borrow immutable LL, OF and ML decoding rows built
  at compile time from the predefined distributions. A `TableView` carries
  the rows and initial-state width, whether the rows are static, owned by
  the decoder or borrowed from a dictionary. Selecting a basic mode needs
  no allocation or table construction, including the first block of a cold
  decoder. RLE and described modes allocate private storage on first use
  and reuse it thereafter. A frame start forgets which table repeat mode
  may use; selecting a basic mode again simply restores its static view.
  Private allocations remain reusable when a basic mode replaces them.
- `SeqTable::fill_rows` consumes static per-alphabet symbol rows containing
  the baselines and extra-bit counts. It no longer zeroes and rebuilds a
  64-row symbol workspace for every described table. `spread` still ports
  `ZSTD_buildFSETable_body`: without "less than one" symbols it lays the
  symbols down eight at a time and scatters them with a fixed step,
  unrolled by two with no per-cell tests; otherwise it keeps the skipping
  loop. Tests compare every predefined row with the runtime builder and
  compare custom tables across the alphabets' symbols and accuracy logs.
  Header parsing passes the block's existing SIMD token through
  `read_header_on` to `fill_rows_on`; table construction therefore uses
  the selected target features without detecting the CPU per table or row.
  Dictionary parsing outside a block selects its backend once per table.
  `read_header_on` is `#[inline(never)]`. Being generic over the token, it
  was otherwise inlined into the block decoder that also holds the
  sequence loop, and with AVX-512 in the baseline the loop's code then took
  9% more instructions per decode (1645.0M against 1498.0M on silesia.tar
  at `--fast=1`) and 8-12% more time at every level. Portable builds were
  unaffected.
- `Executor<const GROW: bool>`: fixed outputs (`decompress_to_slice`,
  streaming `History`) compile to the loop above with `execute_exactly`
  inline and cold, and so does `UninitOutput`, which zeroes a block's room
  before the block. Growing outputs (`VecOutput`) leave the
  loop with any sequence the wildcopies cannot take (no room for the
  overlength, a match before the output or past the window); the cold
  part of `SequenceTables::execute` appends it when it is at least
  `APPEND_MIN` (1024) bytes and valid, else grows the zeroed room and
  retries it, else runs `execute_exactly` (dictionary, end of output,
  errors in the old order: block size, offset, output full). Then the loop
  resumes.
- `Executor::run_stretch` decodes and executes nearly all of a block's
  sequences: `Executor::run` enters it when at least 16 (`STRETCH_MIN`)
  are left before the block's last one, and it goes on to that one while
  the wildcopies take every sequence. The loop of `run` decodes the last
  sequence, which leaves the states alone, and all of a block that has
  fewer: a stretch costs a call and the copies of the state both ways.
  A sequence the stretch declines is executed by `Executor::execute_here`,
  as the loop of `run` executes its own; the next 8 sequences
  (`STRETCH_PAUSE`) are then decoded one at a time, since the ones that
  reach into a dictionary come together and each would end a stretch at
  once. Four things make the stretch what it is:
  - It is a function of its own (`#[simd]`, `#[inline(never)]`). Inlined
    into `SequenceTables::execute` the loop shared its registers with all
    of that function, and its speed moved by 5% and more with changes to
    code that never runs in it.
  - It works on copies of the container, the states, the repeat offsets,
    the count and the executor's positions, stored back where it ends, and
    the repeat offsets are a variable of their own. In `SequenceDecoder`
    they share a struct with the container and the states; they are
    indexed by a value read from the stream, LLVM does not split an
    aggregate that is indexed by a variable, and so the loop stored and
    reloaded the container and the states for every sequence.
  - It holds no call. A declined sequence ends it, and its refills are
    `BitContainer::reload_in_line`, whose refill near the stream's start
    is in line too, where `reload` calls `reload_tail`. A call inside a
    loop, however cold, leaves only the six registers a call preserves
    for what lives across the loop. The loop of `run` refills the same
    way: a block of a few sequences refills near the start every time,
    and the records with a dictionary took 248 us with `reload` there
    and take 230 with these.
  - It carries the three current rows (`&SeqRow`) from one sequence to the
    next, not the states: a row is one pointer where a state and its table
    are two registers, and the table is then read once per sequence, for
    the next row. The states are taken from the rows' addresses where the
    stretch ends (`states_of`). With the states carried beside the rows,
    LLVM went back to indexing the tables by them.

  Against the loop before it, with the short-offset copies, on an i9-13900K with
  AVX2, 2026-12-15, the minimum of 400 passes (2000 for the records), in
  microseconds, with the reference's time for the same frames:

  | frames (level 3) | before | now | reference |
  | --- | --- | --- | --- |
  | 64 column buffers (`corpus::columns(16, 4)`) | 4152 | 3717 | 3685 |
  | its 16 buffers of ascending keys | 1143 | 1046 | 979 |
  | its 16 buffers of small values | 1286 | 1119 | 1137 |
  | its 16 buffers of decimals | 1289 | 1125 | 1145 |
  | its 16 buffers of offsets | 400 | 400 | 393 |
  | `alice29.txt` | 127 | 116.5 | 114.5 |
  | `corpus::text`, 1 MiB | 591 | 534 | 499 |
  | `corpus::binary`, 1 MiB | 980 | 910 | 925 |
  | 1000 records, one frame each, with a dictionary | 245 | 229 | 160 |
  | the same records without a dictionary | 1292 | 1291 | 1195 |

  The records with a dictionary then went to 200 us with
  `Executor::copy_from_dictionary`, below under Dictionaries, and the
  records without one to 1207 us with `HuffmanTable::read_on`, above
  under Huffman literals.

  The stretch runs 1970.3M instructions for 40 passes over the column
  buffers, where the old loop ran 2095.8M and the reference's
  `ZSTD_decompressSequences` runs 1732.1M. The keys show what the entry
  condition is worth: their sequences take a third of a bit each, a
  block's bitstream is some 350 bytes, and a stretch that started 64
  bytes from the stream's start and ended 16 bytes from it, as the first
  one did, left 18% of them to the loop of `run`.
- Tried with it and not kept (same host and date):
  - A stretch for blocks of 4 sequences and more: the records with a
    dictionary, some 8 sequences a frame and nearly all of them matches
    into the dictionary, took 273 us where they take 251 without a
    stretch (both before `run` refilled in line).
  - The same loop inlined in `Executor::run`, with fixed outputs
    executing declined sequences where they are: as fast on columns and
    text, but 11% slower on small frames with a dictionary, and it lost
    its whole gain when the cautious loop next to it changed.
  - Decoding up to 64 sequences ahead of their execution, in one function
    or with the decoding loop in a function of its own: 11-15% slower.
    The bitstream is one dependency chain, and interleaved with the
    copies it runs alongside them.
  - A reader that holds the stream up to the container's last byte, to
    drop the position and the refill's bounds test: 6% slower. The
    compiler did not prove that the shortened slice keeps a word and
    selected between it and an empty slice.
- An offset with more than one extra bit is read with `BitContainer::read`
  (`sub`, `shrx`, `bzhi`), not `look_nonzero`, whose two shifts each need a
  negated count: four instructions fewer per such sequence.
- Decoding refills once per sequence and once more when the sequence's
  extra bits exceed `64 - 7 - (9 + 9 + 8)`, as the reference does.
  Literal and match lengths with zero extra bits use their baselines
  directly; they do not perform a zero-width shift and mask.
- Errors keep the old order: literal overrun, block size, offset (and
  output room for caller-sized buffers).

### Copies

`copy.rs` holds the wildcopies (`ZSTD_wildcopy`, `ZSTD_overlapCopy8`):

| Case | Copy |
| --- | --- |
| literals | one 16-byte chunk, then 32-byte chunks |
| match, offset >= 32 | 32-byte chunks; the first is copied from the output split at the literals' end, whose history's last `offset` bytes provably hold it, so it needs no bounds check |
| match, 16 <= offset < 32 | 16-byte chunks |
| match, offset < 16, `Shuffle` | the first 16 bytes as `Scalar` (offset spreading, then one 8-byte chunk); a longer match loads those 16 bytes as a `u8x16` and `ROTATE[offset]` turns each chunk's vector into the next's |
| match, offset < 16, `Scalar` | the reference's offset spreading (`dec32table`/`dec64table`), then 8-byte chunks |
| end of a fixed output, match not overlapping what it writes | `copy_short` for literals and match: up to 32 bytes as two overlapping chunks of 16, 8, 4 or 2 bytes, `memcpy` beyond |
| end of buffer | `execute_exactly`: exact literal copy, `exact_match` doubling copies |

The source of a short-offset match was usually written by the sequence
just before it. An 8-byte load can take those bytes from one pending
store; a 16-byte load of the same place spans two stores and waits until
both have left the store buffer. Most such matches end within 16 bytes,
so `Shuffle` starts with the 8-byte steps and uses its vector only for
the rest of a long match, where one such wait is spread over many chunks.
Against a 16-byte load at the start of every such match this takes 2-7%
fewer cycles on column buffers (integers, decimals, offsets) and 2-5%
fewer on text and CSV, with 2-4% fewer instructions (Threadripper PRO
3975WX, AVX2, 2026-12-04; `decompress-frames/columns` in
`benches/decompress.rs`).

Fast copies write up to `WILDCOPY_OVERLENGTH` (32) bytes past a sequence
and read as far past its source; the executor uses them only when the
output has that room, and literals always carry 32 readable bytes after
their end (`Literals`): raw literals are borrowed in place when the block
holds 32 more bytes after them, and copied otherwise.

### Index masks

Release-mode `usize` additions may wrap, so `out[i..i + 16]` normally
costs an overflow test and a bounds test. The sequence executor cuts the
output to start at `max(history_start, op - window)` — no valid match
reaches further back — so every index is below `0xF000_0000 + 2^20`
(compile-time asserted against `DecodeLimits::UNBOUNDED_WINDOW_SIZE`), and
`copy::idx` masks operands to 32 bits. The masked sums provably do not
wrap, which lets the compiler relate the executor's room tests to the
copies' bounds checks and drop many of them. The masks never change a
valid index.

### Dictionaries

A dictionary adds nothing to the per-sequence fast path, the stretch. Its
content is not copied into the output: `Executor` carries it as a slice.
The stretch's test is the one the fast path always had,
`offset > lit_end || offset > window`; a sequence failing it ends the
stretch. The loop of `Executor::run` then executes it, and the sequences
it decodes itself, through `Executor::execute_here`:

```mermaid
flowchart TD
    Seq[sequence] --> Has{dictionary?}
    Has -->|no| End
    Has -->|yes| In{"match starts before the output, inside the dictionary, and ends 32 bytes or more before its end; output and literals have 32 bytes of room"}
    In -->|yes| Chunks[copy_from_dictionary: literals in chunks, then the match in chunks from the dictionary]
    In -->|no| End{"GROW = false, the sequence ends within 32 bytes of the output's end and inside it, and its match is all in the dictionary or all in the output, at an offset of its length or more"}
    End -->|yes| Short["copy_at_the_end: copy_short for the literals and for the match"]
    End -->|no| Exe[Executor::execute]
    Exe -->|"offset > lit_end or > window, or no room"| Exact[execute_exactly, cold: errors; head of the match from the dictionary's tail, the rest from the output]
    Exe -->|else| Wild[wildcopies within the output]
```

`copy_from_dictionary` is `copy::wildcopy_literals` twice, the second
time with the dictionary as the source: a match that lies in the
dictionary cannot overlap the output, so it is copied as literals are.
The 32 bytes of the dictionary after the match stand for the overlength
that the literal buffer has after its literals. Anything else is left to
`execute`, with nothing written: a match that ends within 32 bytes of
the dictionary's end or crosses into the output, an offset beyond the
dictionary, a sequence without room for the overlength. Those reach
`execute_exactly` as before, which reports the error or copies the
match's head from the dictionary's tail and the rest from the output.

The test is apart from `execute`, not a branch inside it, because the
stretch must compile as if it did not exist: as a branch of `execute`
that a constant turned off in the stretch, it still left the stretch
with 2122M instructions for 40 passes over the column buffers where it
has 1970M, and column buffers decoded 6% slower.

Small frames with a dictionary hold little but such matches: the
thousand records below have some 8 sequences each, nearly all of them
into the dictionary, and `execute_exactly` with its two `memcpy` calls
took a third of the instructions their sequences cost. On an i9-13900K
(AVX2, pinned, 2026-12-15), the minimum of 2000 passes over the thousand
frames: 229 us before, 200 us now, 161 us for zstd 1.6.0; 2410M
instructions for 400 passes before, 2210M now, 1973M for the reference.
Extending the test to matches that end within 32 bytes of the
dictionary's end, with an exact copy in line, changed nothing (200 us)
and was not kept.

`copy_at_the_end` is for the end of an output that does not grow. The
one-shot decoder cuts each frame's output to its declared size, since
the caller is promised that nothing after it is written, so the last
sequences of every frame lack the room the chunked copies need: two or
three of the eight in a record of 120 bytes. They went to
`execute_exactly`, 78 instructions and two `memcpy` calls each time,
130 in all. A sequence whose match does not overlap what it writes,
because it lies in the dictionary or at an offset of its length or more,
is now copied in line by `copy::copy_short`: up to 32 bytes as two
chunks that overlap, of 16, 8, 4 or 2 bytes, which is what `memcpy` does
once it has been called. Whatever else, or anything invalid, is left to
`execute` and `execute_exactly` as before, with nothing written. The
thousand records with a dictionary decode in 188 us where they took 200
(2154M instructions for 400 passes where they took 2210M); frames
without a dictionary and large frames are unchanged. The dictionary's
tables are picked once per block (`TableSlot::get`), and its repeat
offsets once per frame. The index bounds above are unchanged: the cut
output still starts at the history's first byte or a window before the
block.

Measured on a loaded i7-13700KF (AVX2, pinned), `cargo bench --bench
decompress -- 'decompress-(dictionary|small)'`: a thousand JSON-like
records of about 120 bytes, each its own level-3 frame with a 16 KiB
dictionary trained on similar records, decode in 198 µs against zstd
1.5.7's 135 µs (1.47x), and the same records compressed without a
dictionary in 1.60 ms against 1.11 ms (1.44x). The dictionary adds no gap
of its own beyond the decoder's per-frame overhead on tiny frames. Frames
without a dictionary decode as before: on a quiet host, text level 1
2.12 → 2.06 ms, text level 3 1.85 → 1.80 ms, binary level 3 3.49 →
3.43 ms, random 19.7 → 19.1 µs, streaming mixed 2.46 → 2.44 ms (Criterion
medians, before and after the change).

## Output paths

```mermaid
flowchart LR
    ToSlice[decompress_to_slice] --> Direct{decode_to_slice: every frame declares a size that fits?}
    Direct -->|yes| Slice[SliceOutput: frame cut at its declared end]
    Direct -->|no, or any error| Session[incremental session over History]
    ToUninit[decompress_to_uninit] --> DirectU{decode_to_uninit: same test}
    DirectU -->|yes| Uninit[UninitOutput: BorrowedBuf zeroed a block's room before each compressed block, cut at the declared end]
    DirectU -->|no, or any error| SessionU[process_uninit over History]
    Into[decompress / decompress_into] --> Cut[decode_all: VecOutput, declared frames cut at their end]
    Cut -->|any error| Uncut[reset, rerun with VecOutput uncut: defines the error]
    Process[DecoderSession::process] --> History[History: prepare / commit]
```

`decompress` and `decompress_into` write through `VecOutput`, which owns
three decisions per frame and block:

```mermaid
flowchart TD
    Begin[begin_frame: content size, unread input] --> Declared{declared size?}
    Declared -->|yes| Reserve["reserve min(declared end, filled + 32 x unread input)"]
    Declared -->|no| Grow
    Reserve --> Block
    Grow[no reservation] --> Block
    Block[next block] --> Kind{raw or RLE?}
    Kind -->|yes| Place["place: extend_from_slice / resize with the byte, one pass"]
    Kind -->|compressed| Slack["reserve capacity only; BlockOutput: grow 4 KiB of zeros on demand, append long sequences and trailing literals"]
    Place --> Account[FrameDecoder::account_block: checksum, size checks]
    Slack --> Decode[FrameDecoder::decode_block] --> Account
```

- `Stream::walk` is the one-shot frame grammar over an `Output`.
  `SliceOutput` cuts the caller's slice at each frame's declared end, so
  chunked copies never touch bytes past the output and the rest of `dst`
  stays unchanged.
- `VecOutput` cuts a declared frame's blocks at its end, like
  `SliceOutput`, so no slack past the output is zeroed or kept. A frame that
  overruns its declared size then fails with `OutputTooSmall` instead of the
  reference's `ContentSizeMismatch`, so `decode_all` resets the stream and
  reruns the input uncut on any error; the uncut pass defines every error and
  leaves the vector as it was.
- Capacity grows by doubling (`grow_output`/`reserve_output`), never past
  twice the requested length. When the frame's last request is within that
  factor, capacity jumps straight to it, so a declared frame ends with no
  reallocation and no spare capacity. At a frame start, a declared size is
  reserved only up to 32 output bytes per unread input byte
  (`PLAUSIBLE_RATIO`): an allocation always needs input in proportion, and
  a frame that claims more grows with its actual output.
- Raw and RLE blocks are appended in one pass (`Output::place`):
  `extend_from_slice` or `resize` with the run byte write straight into spare
  capacity. Compressed blocks write through `BlockOutput` (`block.rs`): the
  buffer's initialized prefix, which `VecOutput` extends on demand
  (`grow`, 4 KiB of zeros at a time, up to the block's room cut at the
  frame's end) and by `append` (cut at the
  output's end, then `extend_from_slice` for the literals and doubling
  `extend_from_within` for the match). Sequences of 1 KiB or more, a
  block's trailing literals and literal-only blocks are therefore written
  once; shorter sequences still need zeroed room for the wildcopies' 32
  bytes of overlength, since safe Rust cannot hand the decoder
  uninitialized memory. Caller slices, `UninitOutput` and `History` are
  fixed (`grows() == false`).

```mermaid
flowchart TD
    Loop["Executor::<true>::run: decode + wildcopy"] -->|all done| Rest[room.put remaining literals]
    Loop -->|sequence does not fit, or leaves the window or output| Cold{valid, inside window and block?}
    Cold -->|"yes, >= APPEND_MIN"| Append["room.append: extend_from_slice + extend_from_within"]
    Cold -->|yes, short| Grow["room.grow: zero 4 KiB more"] -->|grew| Retry[retry the sequence] --> Loop
    Cold -->|no, or cannot grow| Exact["grow to the sequence end; execute_exactly"]
    Append --> Loop
    Exact --> Loop
```
- `UninitOutput` is `SliceOutput` over a `BorrowedBuf`: `reserve` zeroes a
  compressed block's whole room (cut at the frame's end) before the block,
  which then runs the fixed sequence loop, and `place` writes raw and RLE
  blocks once, over the zeroed
  bytes and then appended. See
  [uninitialized output](decoder-uninit-output.md).
- `decompress_to_slice` tries the direct path and, when a frame has no
  content size, does not fit, or anything fails, reruns the whole input
  through the incremental session, which defines the method's results and
  errors.
- `History` keeps an initialized buffer with a fill mark; `prepare`
  compacts as before and ensures room for a block plus the overlength,
  `commit` records the block's end.
- The literal buffer only grows, so blocks of varying sizes zero nothing
  but its new tail. A four-stream section of at least 4 KiB grows it to
  `FIXED_OUT` bytes once, for the fixed-size pair loop.

### Write prefetch of the next block

```mermaid
sequenceDiagram
    participant S as Stream::walk
    participant O as Output (Uninit / Slice / Vec)
    participant B as BlockDecoder::decode_compressed
    participant H as Huffman fast loop
    S->>O: reserve(block_max)
    O->>O: zero this block's room (UninitOutput only)
    O->>O: ahead = next_room(room end, block_max, limit)
    S->>B: decode(out)
    B->>O: out.ahead()
    B->>H: decode_streams(..., ahead)
    loop every round
        H->>H: lookups and refills
        H->>H: ahead.step(): prefetchw two lines, advance 128 bytes
    end
    B->>B: sequences
    loop every sequence, while a whole room follows in a fixed output
        B->>B: literals and match copied
        B->>B: prefetch_write(out, match end + 128 KiB): one prefetchw
    end
    S->>O: commit; next reserve zeroes lines already cached
```

A caller's buffer is usually not cached when the decoder reaches it. The
reference decodes a large block's literals into the end of the block's own
output (`ZSTD_in_dst`), so its literal loop takes those misses while it
computes. Here literals go to the decoder's own buffer, and an
uninitialized output is zeroed a block's room at a time before the block
(`UninitOutput::reserve`), a `memset` whose misses nothing overlaps.

`Output::reserve` therefore also records the `block_max` bytes after the
current block's room (`next_room`, cut at the frame's end for caller
slices, at the capacity for a vector) as a `WriteAhead`
(`decompressor::core::ahead`), which `BlockOutput::ahead` hands to the
block's literal decoding. `single_rounds`, `single_rounds_lockstep`,
`pair_rounds_fixed` and `pair_rounds_lockstep` call `WriteAhead::step`
once per round: two
`prefetchw` hints (`branches::prefetch_write_data`, safe inline assembly;
nothing on targets without one, and nothing under Miri) and an advance of
128 bytes, until the range is covered. The loops are bound by their lookup
chains and leave memory bandwidth idle, so the misses overlap decoding;
the next block's zeroing (or its first writes into a caller's slice or a
vector's spare capacity) then finds the lines cached. A prefetch never
faults and changes no result, so the range needs no bounds proof; history
outputs, dictionaries and the cold paths pass `WriteAhead::NONE`.

The literal loops cannot prefetch for a block whose literals are stored
raw or as a run (the `--fast` levels store them all raw), or one with few
literals. The fixed-output sequence loop therefore prefetches as well:
after each sequence it executes, one `prefetchw` of the byte
`BLOCK_SIZE_MAX` (128 KiB) past the sequence's end
(`ahead::prefetch_write`). The address is the loop's output position plus
a constant, so it costs one `lea` and the hint and needs no cursor: every
byte of a later block's room is 128 KiB past a byte an earlier sequence
wrote, whatever the blocks' sizes. Lines a long sequence skips stay
unfetched.

The hint is compiled in or out (`Executor<GROW, AHEAD>`), and
`SequenceTables::execute` picks the loop once per block: with it while a
whole 128 KiB room follows this block's in the output
(`WriteAhead::covers`), so that every prefetched address lies inside the
output, and without it for the last blocks of an output, outputs shorter
than two rooms, history outputs and windows below 128 KiB. An address
past the output may be unmapped, where a hint costs a page walk for
nothing. The growing output (`Executor::<true, false>`) does not
prefetch.

```mermaid
flowchart TD
    Block[SequenceTables::execute] --> Grows{output grows?}
    Grows -->|yes| G["Executor<true, false>: stops for the cold path"]
    Grows -->|no| Room{"room.ahead().covers(128 KiB)?"}
    Room -->|yes| A["Executor<false, true>: prefetchw [out + match end + 128 KiB] per sequence"]
    Room -->|no| N["Executor<false, false>: no hint"]
```

Measured on silesia.tar through `mzstd_decompress` (the same lzbench
build, 2026-11-12, best of twelve decodes in each of three interleaved
rounds, ratio to zstd 1.5.7): level -5 from 0.918 to 1.001, level 1 from
0.935 to 0.959, level 8 from 0.959 to 0.983. Before, the zeroing `memset`
of a `--fast` frame took 52M cycles per decode, an eighth of the decode,
although the block loops themselves took fewer cycles than the
reference's (317M against 362M). Variants measured the same way: the
distance held in the executor and chosen per block (a block's room, or
nothing) 0.987, 0.937 and 0.968, six more instructions per sequence from
the loop's changed register allocation; a bound tested per sequence
0.979, 0.946 and 0.953; a second line per sequence (`+ 64`) 0.990, 0.944
and 0.967; and without the literal loops' hint, now that the sequence
loop has one, 0.935 at level 1 against 0.926 with both, 0.964 against
0.976 at level 8 and 0.977 against 0.967 at level 15, so the literal
loops keep theirs.

Measured on silesia.tar through `mzstd_decompress` in lzbench master
`a6fa8aa` (one pinned vCPU of a Ryzen 9 7950X VDS, native build, three
interleaved rounds, ratio to zstd 1.5.7 in the same run; the host's noise
is about ±3%), for the literal loops' hint alone: without prefetch 0.876-0.900 at level 1 and 0.887-0.926 at
level 8; one line per round 0.913-0.938 and 0.923-0.927; two lines
0.903-0.941, 0.945-0.975 and 0.913-1.016 at level 19. Four lines measured
no better than two. The hint costs the literal loops about 1% on x-ray,
whose literals leave little else to overlap.

## Measurements

`cargo bench --bench decompress -- --warm-up-time 1 --measurement-time 3`,
pinned to one core of an i7-13700KF (AVX2 backend). Frames are written by
zstd 1.5.7 from `zstd_ffi::corpus` inputs and decoded with reused contexts,
`decompress_to_slice` against `ZSTD_decompressDCtx`. Times are Criterion
medians; "before" is the scalar port this replaced.

| Case | before | now | zstd 1.5.7 | ratio |
| --- | --- | --- | --- | --- |
| text 4 MiB, level 1 | 5.96 ms | 2.14 ms | 1.81 ms | 1.18 |
| text 4 MiB, level 3 | 4.47 ms | 1.86 ms | 1.64 ms | 1.13 |
| text 4 MiB, level 19 | 2.70 ms | 1.10 ms | 1.05 ms | 1.05 |
| binary 4 MiB, level 1 | 18.89 ms | 2.13 ms | 2.28 ms | 0.93 |
| binary 4 MiB, level 3 | 14.37 ms | 3.52 ms | 3.28 ms | 1.07 |
| binary 4 MiB, level 19 | 15.98 ms | 4.73 ms | 4.34 ms | 1.09 |
| random 1 MiB, levels 1-19 | 64.5 µs | 19.8-21.3 µs | 19.6-21.4 µs | 0.99-1.04 |
| text+binary+text 12 MiB, LDM | 18.02 ms | 5.06 ms | 4.79 ms | 1.06 |
| mixed 4 MiB, streaming | 7.26 ms | 2.48 ms | — | — |

Both decoders run near five instructions per cycle on these inputs, so
instruction counts (callgrind) track time closely. When these were
measured, the remaining gap was in the sequence loop (about 140
instructions per sequence against the reference's 125, mostly bounds
checks and bit-count masks) and the pair Huffman loop; the loop has since
reached the reference's count (see the known gaps).

`mzstd_decompress` over silesia.tar (211,957,760 bytes, streams from the
zstd 1.5.7 CLI with `-T1`), best of six one-shot calls into a reused
destination, one pinned core of a Ryzen 9 7950X, cdylibs with fat LTO and
one codegen unit, MB/s averaged over two interleaved rounds (2026-11-03).
"native" is `-C target-cpu=native`, as lzbench builds; "portable" is the
default target. "before" is v0.2.9; "after" adds the three-and-one pair
loop for AVX-512 contexts (`pair_rounds_serial`, since replaced by
`pair_rounds_lockstep`) and
zeroing each block's room at once
([uninitialized output](decoder-uninit-output.md)):

| level | native before | native after | portable before | portable after |
| --- | --- | --- | --- | --- |
| `--fast=5` | 2105 | 2302 | 2292 | 2448 |
| `--fast=1` | 1881 | 2050 | 2080 | 2196 |
| `-1` | 1296 | 1622 | 1631 | 1707 |
| `-3` | 1317 | 1490 | 1515 | 1571 |
| `-9` | 1468 | 1612 | 1616 | 1694 |
| `-19` | 1363 | 1456 | 1470 | 1535 |

Keeping `read_header_on` out of line (the "fix" columns; same host,
three interleaved rounds, best of 18 decodes per value) then made the
native build faster than the portable one at every level:

| level | v0.2.5 native | v0.2.10 native | fix native | v0.2.10 portable | fix portable |
| --- | --- | --- | --- | --- | --- |
| `--fast=5` | 2314 | 2313 | 2594 | 2443 | 2455 |
| `--fast=1` | 2042 | 2061 | 2301 | 2192 | 2197 |
| `-1` | 1343 | 1625 | 1765 | 1724 | 1708 |
| `-3` | 1253 | 1486 | 1654 | 1597 | 1591 |
| `-9` | 1354 | 1630 | 1766 | 1713 | 1705 |
| `-19` | 1315 | 1463 | 1614 | 1552 | 1556 |

Portable builds never run the serial loop (their block loops use AVX2), so
their gain is the zeroing alone. With the zeroing held fixed, the serial
loop takes level `-1` from 1372 to 1622 MB/s in the native build and leaves
the other levels within 1.5%.

XXH64 checksums are not vectorized: each of its four lanes is a serial
multiply-rotate-multiply chain, and AVX2 has no 64-bit vector multiply. A
`u64x4` kernel measured 11.8 GB/s against 20.9 GB/s for the scalar code,
which already matches the reference's 21 GB/s.

## Known gaps

- The block decoder inlines the whole sequence loop, and its code moves
  with whatever else is inlined into it: v0.2.9's generic
  `read_header_on` cost 8-12% in AVX-512 builds alone. Check changes to
  `block`, `literals` and `sequences` with `-C target-cpu=native` as well
  as a portable build, by instruction counts per decode as well as time.
- On a Zen 4 EPYC 9554, lzbench measured v0.2.10 8% slower than 0.2.5 at
  the `--fast` levels and within 3% at levels 1-19 (inikep/lzbench#363);
  the same EPYC already measured 0.2.6's per-block zeroing 1-3% slower
  than 0.2.5's whole-destination zeroing, the reverse of the Ryzen 9
  7950X. The out-of-line `read_header_on` is not yet measured there.

- Literal-heavy inputs decode slowest against the reference: Silesia x-ray
  at level 1 0.85x (Silesia run of 2026-10-30,
  Ryzen 9 7950X, reused contexts; since replaced by
  [lzbench](../docs/benchmarks/lzbench-2026-11-12.md)), where both decoders spend
  77-79% of their time in the four-stream pair loop. `pair_rounds_fixed`
  takes 72.6 cycles per round against the reference's 61.5 (242
  instructions against 221): the compiler keeps two streams' containers on
  the stack between rounds, on their dependency chains (22.6M
  store-to-load interlocks against 6.9M for 30 decodes). A branch-checked
  refill and other stream orders measured slower. In AVX-512 builds the
  lockstep loops still trail the assembly loops that lzbench's zstd links
  (`huf_decompress_amd64.S`). On silesia.tar at level 1 (2026-11-12,
  sampled, per decode) the pair loop takes about 90-105M cycles against
  85M and the single-symbol loop about 61-68M against 53M; on x-ray
  (1 MiB) a decode takes 3.1M cycles against 2.6M. What is left is in the
  refills: the compiler still passes one of the four containers through
  the stack there (`tzcnt` of a stack slot), which adds a store and a
  load to that stream's chain every round, and nothing in the source
  decides which values it spills.
- Measured and rejected (2026-11-08, same input): the four streams'
  containers in one `fearless_simd` `u64x4`, with the lookup index, the
  consumed bits (`shlv_u64x4`) and the rounds in vector form, and the row
  loads, stores and refills per lane. It executed the fewest instructions
  (8.0M against 12.6M) but took 7.36M cycles against 3.32M at 1.1
  instructions per cycle: LLVM turned the per-lane row loads into
  `vpgatherqd`, whose latency sits on every stream's lookup chain. A
  gather cannot be written explicitly either: `_mm256_i64gather_epi32`
  takes a raw pointer and stays `unsafe` inside `fearless_simd::kernel!`,
  whose other intrinsics (`_mm256_sllv_epi64` and the like) are the
  operations the portable types already give.
- Measured and rejected (2026-11-09, C-written frames at level 1): the
  four-stream sections of four consecutive blocks decoded together, every
  lookup step taking one pair from each of the sixteen streams, which a
  decoder could do without changing the format. Even in an SSE4.2 build,
  where nothing can become a gather, sixteen chains decoded at 0.69x the
  speed of one section at a time on x-ray and 0.73-0.76x on mozilla and
  dickens (0.60-0.82x with AVX2 or AVX-512 features, whose builds also
  vectorize the step into gathers). Sixteen containers, positions and
  output positions do not fit in fifteen registers: every chain step then
  loads and stores its state, and the store-to-load latency joins the
  chain. More chains do not help a loop that already overlaps three or
  four.
- Measured and rejected (2026-11-08, same input): the AVX-512 pair loop
  over one shared buffer, the output at its start and the streams copied
  after it (`FIXED_OUT + BLOCK_SIZE_MAX + 8` bytes), with refills masked
  into the copy instead of clamped to a limit. One base and no limit freed
  registers and cut the loop to 11.85M instructions from 12.56M, but not
  its cycles (3.23M against 3.23M, eight rounds): the three-plus-one order
  is bound by the fourth stream's lookup chain, which runs alone. All four
  streams interleaved, as the reference's asm does, vectorized again into
  gathers (6.4M cycles) even with one or two streams indexing by
  `rotate_left(11) & 0x7ff`, which LLVM folds back into the same shift.
- Empty and tiny frames through `Decompressor::decompress`: since the
  lockstep loops and the write prefetch were added, LLVM no longer
  inlines `decode_into` and `trim` into `decompress`, and a cold call
  executes 31 more instructions (726 against 695 for an empty frame, 901
  against 870 for a 44-byte one; `perf stat` on the comparison's `profile`
  binary, 2026-11-12). The cold comparison of that day measures such
  frames at 47.5x and 33.2x the reference's speed against 53.4x and 39.8x
  on 2026-11-09, of which this accounts for about 4%. `#[inline]` on both
  functions was measured and brings the calls to 713 and 888
  instructions, not back to 695 and 870; it is not applied.
- Large outputs: with both write prefetches and the lockstep Huffman
  loops, silesia.tar decodes at zstd 1.5.7's speed at `--fast` 5 and 3
  (1.006 and 0.998, fastest of three rounds), at 0.987 of it at `--fast`
  1, at 0.947-0.965 at levels 1 to 8 and at 0.936-0.966 at levels 11 to
  22 in [lzbench](../docs/benchmarks/lzbench-2026-11-12.md)
  (2026-11-12; 0.2.13 in the same rounds: 0.924-0.931 at the `--fast`
  levels, 0.935-0.959 at levels 1 to 8). At level 1 the sequence loops
  take no more cycles than the reference's (349-398M against 382-459M per
  decode over three sampled runs) and the rest of the gap is the
  four-stream Huffman loops: about 190M cycles against 152-170M for the
  reference's assembly loops, after the lockstep loops (195-217M and
  580M instructions against 458M before them).
- Measured and rejected (2026-11-12, silesia.tar level 1 through
  `mzstd_decompress`): the three-and-one loop of the time
  (`pair_rounds_serial`) with every phase three
  streams wide, four groups of three that each leave out another stream,
  so that no stream decodes a round alone. It decoded at 0.921 of zstd's
  speed against 0.947 for the three-plus-one order (levels 3 and 8:
  0.974 and 0.969 against 0.978 and 0.971): the idle stream's container
  and position go to the stack at every group boundary, and the fourth
  stream's lone round was not what bounds the loop.
- Measured and rejected (2026-11-08, lzbench on silesia.tar, ratio to zstd
  1.5.7 in the same run, medians of three): writing the uninitialized
  output in place behind a checked initialized front, as a safe
  `WriteFront` type would (each chunk write tests that it starts at or
  before the front and moves the front; reads test that they end below
  it), instead of zeroing each block's room. Simulated in the copy kernels,
  the checks added 22-27% instructions per decode (dickens 2 MiB level 1:
  25.1M to 30.7M) and decoded at 0.866-0.876 of zstd's speed at levels 1,
  8 and 15, against 0.932-0.949 with zeroing and the write prefetch. Even
  with no zeroing and no checks at all (an `unsafe` cast, for the
  measurement only) the decoder reached 0.960-0.984: the zeroing left
  costs about 3%.

- Measured and rejected (2026-10-29, Ryzen 9 7950X, Alice level 1): the
  repeat offsets as scalars, a packed `u64` pair, permuted slots, a ring
  of four slots, the states kept local to the loop, a clamped refill
  position, and the window test left out where the window covers the
  output. Each changed the sequence loop's register allocation for the
  worse: 2-12 more instructions per sequence and 2-14% slower, although the
  ring cut store-to-load interlocks from 196M to 109M (the reference:
  136M) for 3000 decodes. Shifting `[u32; 3]` in memory reloads two
  offsets across two stores of different widths, about two interlocks per
  sequence, but at about five instructions per cycle the loop is bound by
  its instruction count, which the interlocks barely change.

- Measured and rejected for `decompress` (2026-10-14): appending every
  sequence to the vector with `extend_from_slice`/`extend_from_within` is
  slower (Alice level 1: 110 µs against 96 µs) because every chunk reloads
  and stores the vector's length through memory, which serializes the
  copies; appending only sequences of 1 KiB or more is what `VecOutput`
  does now. Decoding a batch of sequences before executing it, in two
  out-of-line loops, executes about 15% more instructions; one allocation
  for the three sequence tables changes nothing.
- Measured and rejected (2026-10-15, `silesia.tar` levels 1, 3 and 19):
  copying matches with offsets of 32 or more in 16-byte chunks, as
  `ZSTD_wildcopy` does, instead of 32-byte ones (no faster; the hot store
  after the match load is a cache miss on the match source, which the
  reference pays too).
- With the default 16 codegen units, a size change in `huffman.rs` or
  `fse.rs` moves the unchanged `SequenceTables::execute` by about ±1.6%
  of its instructions (26.45M against 26.87M on Alice level 3, identical
  source), and its time by about ±2%. The table builds rejected on
  2026-10-15 for a 2.5-4% slowdown were measured through that noise; with
  `execute` controlled for they are faster and are now in place. Check
  loop changes by `execute`'s instructions per sequence or a
  `codegen-units = 1` build, not by time alone.
- Measured and rejected (2026-10-18, i7-13700KF): per-stream staging
  buffers in the pair loop (fewer instructions per round, more
  mispredictions and more Huffman instructions overall); a run-based pair
  table build (no fewer instructions, more mispredictions); zeroing growing
  output in 2-16 KiB chunks without appends (±0.5%), or with `prefetchw`
  16 KiB ahead of the zeroed front (Alice 2% slower); 64 KiB zeroing
  chunks (14-23% slower on the 64 KiB binary input, which they zero
  whole); the cold path for growing outputs as a separate `#[cold]`
  function (1% fewer instructions, 6-8% slower on Alice from layout).
  Sequence-loop rewrites each added instructions per sequence on Alice
  level 1: one bounds test per refill instead of two (+1.0), literals as
  an advancing slice (+5.0, +7.0 with a merged offset/window test),
  current rows held by value (+24.9) or by reference (+11.0), the decoder
  copied into `run` (+12.1), the fixed-output loop out of the function
  (+3.0); repeat offsets as `[u64; 3]` (+2.9% in total, no faster) or
  packed into a `u64` and a `u32` (+12.4%, slower). Almost any change to
  this function moves its register allocation by 1 to 25 instructions per
  sequence. Executing matches that start in a dictionary inline (the
  extDict branch of `ZSTD_execSequence`) made dictionary decoding 9%
  faster but large decodes without a dictionary 1.5-3% slower through the
  same code-generation shift; it is not kept.

- The one-shot sequence loop executes 126.7 instructions per sequence on
  Alice level 1 (AVX2 code, Ryzen 9 7950X, 2026-10-29) against the
  reference's 118.8; both spill the decoder state to the stack on every
  sequence. It is the largest remaining gap: 74-89% of decoding time at
  every level, against the reference's 77-90%. Literal-heavy text (Alice)
  still decodes a few percent slower than the reference through
  `decompress`: the Huffman
  pair loop originally executed about 13.2 instructions per lookup against
  the reference's 11.25 (spills: four streams' bits, positions and outputs
  plus their bases do not fit in 15 registers), before the interleaved
  three-stream schedule above and the fixed-size loop, which keeps two of
  its four streams' containers in registers across a round and stores the
  other two between rounds. The single-symbol loop used 8.8
  per symbol against 8.2, and about 2% of the time zeroes room for short
  sequences (`VecOutput::grow`). Both loops are limited by each stream's
  chain of dependent lookups, as the reference's are: removing 9-12% of
  their instructions made no measurable difference in a `codegen-units =
  1` build. Raw-literal frames (Alice level -5) decode at
  parity.
- `SeqTable::fill_rows` still runs outside the SIMD dispatch, without
  BMI or LZCNT in a portable build. Its alphabet rows are now static and
  constructing a `BitCount` no longer needs a table lookup. Building the
  pair table costs about 6K instructions per tree beyond its 8 KiB zeroed
  allocation.
- `decompress_to_slice` on 4 MiB of text is about 11% slower than
  `ZSTD_decompressDCtx` (level 1: 2.18 ms against 1.85 ms; level 3:
  1.89 ms against 1.65 ms) while executing only about 4% more
  instructions (111.9M against 107.3M), so it retires fewer instructions
  per cycle; finding the stall needs a cycle-level profiler, which this
  WSL2 host lacks. One suspect is the repeat-offset shift, which compiles
  to an 8-byte reload spanning two earlier stores that cannot be
  forwarded; `u64` repeat offsets removed that pattern without measurable
  gain.
- `decompress_to_slice` takes the incremental path, with its extra copies,
  for frames without a content size.
- No prefetching variant for long offsets (`ZSTD_decompressSequencesLong`)
  and no split literal buffer.
