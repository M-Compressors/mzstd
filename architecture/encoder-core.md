# Encoder core

`compressor::core` is a port of zstd 1.6.0's `lib/compress` restricted to
what mzstd exposes: no multithreading, no external sequence producers.
[Dictionaries](dictionaries.md) describes the dictionary parts: `cdict`, the
dictMatchState finders and the window's dictionary segment.

The core has one obligation, byte identity: for the same parameters, input
and call sequence it writes the bytes the reference writes. Every function
names its C counterpart in its doc comment. Control flow follows the C code
closely, including heuristics that look arbitrary, because any deviation
changes some frame.

## Module map

```mermaid
graph TD
    Mod["core::mod: compress_once_into, compress_once_uninit, compress_once_append"] --> Cctx[cctx: Engine, params, frame chunks]
    Stream[stream: ZSTD_compressStream2] --> Cctx
    Stream --> Output
    Cctx --> Params[params: levels, bounds, adjust, resolve, CParamMode]
    Cctx --> CDict["cdict: CDict, insert_dictionary, load_dictionary_content"]
    CDict --> Read["entropy::read: FSE_readNCount, HUF_readCTable"]
    Cctx --> Window[window: Segment, Addr, WindowState]
    Cctx --> Block[block: buildSeqStore, entropy, block emit]
    Cctx --> Output["output: fixed slice, incrementally initialized Vec or zeroed-ahead uninit memory"]
    Cctx --> Presplit[presplit: pre-splitter]
    Block --> Split[split_block: post splitter]
    Block --> Stats["block_stats: ZSTD_buildBlockEntropyStats"]
    Split --> Stats
    Cctx --> Super["superblock: targetCBlockSize sub-blocks"]
    Super --> Block
    Super --> Stats
    Block --> MS[match_state: tables, opt state]
    MS --> LB["lazy_box: LazyBox, state allocated on first write"]
    Entropy --> LB
    Block --> Finders
    subgraph Finders[match finders]
        Fast[fast]
        DFast[double_fast]
        Lazy["lazy: hash chain, row, binary tree (+ lazy::row, lazy::count kernels)"]
        Opt["opt: btopt, btultra, btultra2"]
        OptCount["opt_count: match-length kernels"]
        Opt --> OptCount
    end
    Block --> Ldm[ldm + ldm_geartab]
    Ldm --> OptCount
    Block --> Seq[seq_store]
    Block --> Entropy
    subgraph Entropy[entropy]
        Bits[bits] --- Hist[hist]
        Fse[fse] --- Huf[huf]
        Lit[literals] --- Seqs[sequences]
    end
    Finders --> Mem["mem: Mem, Window views, hashes"]
    Window --> Mem
    Error[error: CoreError] -.-> Cctx
```

## Parameters

```mermaid
flowchart TD
    Public[EncoderConfig] -->|internal::requested_params| Req[RequestedParams]
    Req -->|"resolve(pledged size)"| Applied[AppliedParams]
    subgraph resolve["RequestedParams::resolve (ZSTD_getCParamsFromCCtxParams and friends)"]
        Level["level_cparams: DEFAULT_CPARAMS[table][row]"] --> Over[apply explicit overrides]
        Over --> Adjust["adjust_cparams: shrink to source size / hint"]
        Adjust --> Auto["resolve automatic switches: row finder, block splitter, LDM, literal compression, max block size"]
    end
    Applied --> Engine[Engine::begin]
```

`params` holds the level tables from `clevels.h` (four tables by source size),
the parameter bounds, `ZSTD_adjustCParams_internal`, the cycle log and the
automatic switches. A size hint (`ZSTD_c_srcSizeHint`) and a pledged size feed
table selection and window shrinking exactly as in the reference. A level of
0 means 3. Negative levels use the fast row with `target_length` as the
acceleration.

## Engine lifecycle

`cctx::Engine` is `ZSTD_CCtx` without the streaming buffers.

```mermaid
stateDiagram-v2
    [*] --> Created
    Created --> Init: begin(applied, pledged)
    Init --> Ongoing: compress_continue writes the frame header
    Ongoing --> Ongoing: compress_continue (non-last chunks)
    Ongoing --> Ending: last block written
    Ongoing --> Created: compress_end writes epilogue
    Ending --> Created: compress_end writes checksum
    Init --> Created: compress_end on empty input
```

The free function `cctx::write_frame_header` writes the frame header from a
`FrameHeaderFields` value. The engine's method fills in that value: window
log, dictionary ID, checksum and content-size flags, and pledged size.
`write_block_header` writes block headers, and `block::write_sequence_count`
writes a block's `Number_of_Sequences`. These three functions are small and
free of SIMD so that the [formal verification](formal-verification.md) can
translate them and check them against RFC 8878.

`begin` is `ZSTD_resetCCtx_internal`. It does these steps:

- It derives the block size from the window and the pledged size.
- It resets indices on first use, or when they come within 16 MiB of
  `ZSTD_CURRENT_MAX` (`ZSTD_indexTooCloseToMax`).
- It sizes the match state's tables.
- It resets the entropy tables, the repeat offsets, the checksum and the LDM
  state.

Table sizing follows the reference's workspace policy for every finder:

```mermaid
flowchart TD
    Reset["MatchState::reset(cparams, row, reset_index)"] --> Q{"reset_index?"}
    Q -->|yes| Clean["clear, then size: every entry zero"]
    Q -->|no| Keep["keep entries, size: only new entries zero (ZSTD_cwksp_clean_tables)"]
    Clean --> Grow["grow_zeroed: an empty table is allocated zeroed, a used one resized in place"]
    Keep --> Grow
```

When indices continue, every entry left from the previous input lies below
the new window. The finders handle such an entry as follows:

- The fast and dfast finders test each entry against the window before
  reading it.
- The hash chain and row searches stop at the first candidate below
  `lowLimit`.
- The binary trees (lazy and optimal) and the 3-byte table stop at their low
  bounds. Inserting a tree node rewrites both of its cells.

A stale entry therefore acts as the zero it replaces. Keeping the tables
changes no output and saves zeroing them on every call. The row finder's tag
table is likewise never re-zeroed while indices continue (the reference's
`init_once` tags).

Kept row tables of at least 2^14 entries are searched through a view that
moves one 64-entry step further on at every reset (`MatchState::row_view`).
There are eight views in turn, and the first view returns when tables are
cleared. The entries that an input of similar content left behind therefore
lie in rows of unrelated hashes. They match the new input's tags by chance
only.

Without the view, on repeated Alice frames every search found and dismissed
the previous frame's twins. The cost was five times the stale candidates, ten
times the page walks of speculatively prefetched ones, and 1-6% of the row
levels' time.

The reference keeps old entries and new tags apart by salting its hash at
every reset (`ZSTD_advanceHashSalt`). A salt costs an XOR per hash, which
measured 1.5-5% slower on cold row searches, but a view costs nothing per
position. Like the salt, the view changes no frame. A copied dictionary's
rows are written through the context's current view.

```mermaid
stateDiagram-v2
    [*] --> View0: tables allocated (zero)
    View0 --> ViewNext: reset, indices continue (tables kept)
    ViewNext --> ViewNext: reset, indices continue: view + 64 entries mod 8 steps
    ViewNext --> View0: reset with fresh indices or for a dictionary (tables cleared)
    View0 --> View0: reset with fresh indices
    note right of ViewNext
        RowState::new and copy_dictionary_tables
        read and write rows from the 64-byte
        boundary plus row_view
    end note
```

The engine's two block states (`prev`, `next`) are boxed, so confirming a
block swaps two pointers as the reference does.

Their tables are not allocated with them. `Tables` keeps the Huffman table
and the three FSE tables in `LazyBox`es (`core::lazy_box`). The Huffman table
has its own box, and the sequence tables share one (`FseCTables`, which
`FseTables` dereferences to). A box is allocated, zeroed, on its first
mutable access. Before that it reads as one shared static all-zero table, the
value a zeroed table holds.

A table is read only after its repeat mode says a block wrote it. Empty or
tiny inputs, raw literals and blocks without sequences therefore allocate
nothing, as the reference leaves these tables uninitialized in its workspace.
`clone_from` copies in place when both sides are allocated, so
`next.clone_from(prev)` per block never reallocates. `huf::compress` stores a
fresh table with `LazyBox::set`, without zeroing it first.

The optimal parser's `OptState` (its price tables) is a `LazyBox` in
`MatchState` too, allocated only by btopt and above. `reset` and
`build_seq_store` write it only when it exists. `Engine::with_backend` is the
engine's one constructor.

```mermaid
stateDiagram-v2
    [*] --> Unallocated: Engine::with_backend
    Unallocated --> Unallocated: read (static empty table)
    Unallocated --> Allocated: first write (DerefMut, set) or clone_from(allocated)
    Allocated --> Allocated: build / set / clone_from(allocated), in place
    Allocated --> Unallocated: clone_from(unallocated)
```

`compress_continue` is `ZSTD_compressContinue_internal`. It writes the header
once and updates the window. Then `compress_frame_chunk` cuts the input into
blocks, optionally with the pre-splitter's block sizes. It runs overflow
correction and `enforce_max_dist` before each block, and emits each block
through `block::compress_block`.

## Addresses and the window

The reference compares raw pointers into up to three regions:

- its own input buffer
- the caller's input
- the static placeholder a fresh window starts with.

Safe Rust cannot do this, so `window` models the regions:

```mermaid
classDiagram
    class Segment {
        <<enum>>
        Initial
        Buffer
        Input(id)
    }
    class Addr {
        segment: Segment
        offset: i64
    }
    class WindowState {
        base: Addr
        dict_base: Addr
        dict_limit: u32
        low_limit: u32
        next_src: Addr
        update(src, len) bool
        enforce_max_dist(...)
        need_overflow_correction(...)
        correct_overflow(...) u32
        view(segments, block_end) Window
    }
    class Segments {
        buffer: &[u8]
        input: (&[u8], id)
    }
    WindowState --> Addr
    Addr --> Segment
    WindowState ..> Segments : view
```

An `Addr` is a segment plus an offset that may lie outside the segment, as a
`base` pointer does. Indices (`u32`, as in C) are offsets from `base`. The
prefix is `[dict_limit, end)` relative to `base`, and the extDict is
`[low_limit, dict_limit)` relative to `dict_base`.

`view` resolves both ranges to borrowed slices (`mem::Window`). The `Mem`
accessors of these slices take the reference's indices directly, so match
finders read `prefix.read32(index)` where C reads `MEM_read32(base + index)`.

Window updates reproduce `ZSTD_window_update`. Input contiguous with the
previous chunk (same segment, next offset) extends the prefix. Any other
input turns the old prefix into the extDict and starts a new prefix.

Overflow correction (`ZSTD_window_correctOverflow`) rebases indices, and
`MatchState::reduce_index` subtracts the correction from every table entry.
`MZSTD_OVERFLOW_CORRECT_FREQUENTLY` sets `OVERFLOW_CORRECT_FREQUENTLY` at
build time. Correction then runs as early as in the reference built with
`ZSTD_WINDOW_OVERFLOW_CORRECT_FREQUENTLY`, so the rarely reached path is
testable. zstd-ffi's build script reads the same variable.

## Block pipeline

```mermaid
sequenceDiagram
    participant FC as compress_frame_chunk
    participant B as block::compress_block
    participant BS as build_seq_store
    participant MF as match finder
    participant L as ldm
    participant S as split_block
    participant EC as entropy (literals, sequences)
    FC->>B: block [start, end), last?
    B->>BS: run match finding
    alt LDM enabled
        BS->>L: generate_sequences over the block
        L->>MF: block_compress: LDM matches with the finder in between
    else
        BS->>MF: compressor(ms, seq_store, rep, block)
    end
    MF-->>BS: sequences + last literals
    alt target compressed block size set
        FC->>FC: superblock::compress_block instead of B (see target-block-size)
    else post splitter enabled
        B->>S: split sequences into partitions, entropy-cost each
        S->>EC: compress each partition, repeat offsets fixed up
    else
        B->>EC: entropy_compress(seq_store)
    end
    EC-->>B: compressed size, or 0 for "store raw"
    B->>B: RLE block if all bytes equal, raw block if not smaller
    B->>B: confirm entropy and repeat state (prev <- next)
```

- `block::select_block_compressor` is `ZSTD_selectBlockCompressor`. It picks
  one function pointer, once per block and outside the finder's inner loop.
  The choice depends on:
  - the strategy
  - whether the row finder is in use
  - the dictionary mode (`DictMode`, `ZSTD_matchState_dictMode`): noDict,
    extDict, or dictMatchState while a dictionary is attached.

  Before each block `check_dict_validity` and `enforce_max_dist` may detach
  the dictionary.
- `seq_store` holds sequences in the reference's `SeqDef` form (offBase, a
  16-bit literal length and match length with one "long length" escape).
  `fill_codes(backend)` is one pass, dispatched once per block, that turns
  the sequences into codes. In the same loop it produces two results:
  - one four-byte `SeqCodes` per sequence (the three FSE codes and the
    sequence's extra-bit count)
  - the three code histograms (`CodeCounts`) that
    `ZSTD_buildSequencesStatistics` counts with three `HIST_countFast_wksp`
    passes.

  The long-length escape is patched afterwards for its one sequence, counts
  included. Small lengths use packed 16-bit code/width lookup rows. Larger
  stored lengths derive both values from the same high bit. Adding the packed
  LL and ML rows cannot carry from the code byte into the width byte
  (`35 + 52 < 256`), so one shift obtains their combined extra-bit width.
  Exhaustive tests cover every stored 16-bit length and every code
  combination. The original `ll_code` and `ml_code` RFC functions remain
  unchanged.

  The codes buffer only grows, and every entry below `nb_seq` is written
  before it is read. It is kept at four bytes a sequence on purpose. A
  16-byte record holding precomputed extra bits pushed a cold one-shot call's
  peak heap past glibc's dynamic trim threshold. Every call then returned and
  re-faulted about 2.7 MB (text-1m level 3 went from 0.69 ms to 1.03 ms).
- Dense full blocks in the `fast` prefix parser can switch from `SeqStore`
  vector appends to a `SeqCursor`. The cursor writes to the store's kept
  full-block destinations (`FullBlock`: a boxed `[SeqDef; 32768]` and
  `[u8; 128 KiB + 32]`). These are allocated and zeroed on the store's first
  promotion, and every later promotion reuses them.

  Until a store holds a `FullBlock`, a full block starts with the original
  vector writer. After 1024 sequences, the parser decides at the end of a
  complete match/repeat-code chain. If at least 64 KiB of input remains, it
  selects the cursor. Otherwise the vector loop resumes. This keeps the
  initialization cost away from sparse random and long-run inputs. The
  continuation preserves the hash table, current position and raw repeat
  offsets, and changes neither search order nor match decisions.

  Promotion copies the entries the vectors already hold into the
  destinations. Once the store holds a `FullBlock`, every later block that
  fits it starts on the cursor (`SeqStore::has_full_block`). Starting costs
  nothing then, and the block writes no vector entries and copies none at a
  promotion. Measured on 2026-11-08:
  - silesia.tar through `mzstd_compress`, level 1: 601 to 618 MB/s, against
    zstd's 640-643
  - dickens, 2 MiB, levels -1 and 1: 2.5-4% fewer cycles per call.

  The blocks that start on the cursor include blocks shorter than 128 KiB,
  such as the 64 KiB halves the pre-splitter cuts at these levels. Before
  2026-11-12 only full blocks qualified. On silesia.tar about a quarter of
  the finder's instructions then ran in the vector writer (level -5: 3840M to
  3731M instructions per call).

  The cursor owns local counts, and on return the block's entries stay in the
  destinations. `sequences()`, `literals()`, `sequences_mut()` and `nb_seq()`
  read them until `reset`, and `store_last_literals` appends after them.

  Before, the vectors were resized to a full block and truncated again around
  every promotion, which zeroed 384 KiB per dense block. On Silesia nci level
  -1 that was 2.3% of the time, and the call ran 4.5% behind the main branch
  (2026-10-30). With the kept destinations the call runs 1-2.5% ahead of the
  main branch. Cyclic Alice with a reused context gains 2.4-2.9% at levels -5
  to 2. The vector writer is unchanged, because making the vectors themselves
  keep their length cost the dfast and lazy levels 1.5-3.9%.

  At most 32768 matches of at least four bytes fit in 128 KiB. Masks on the
  sequence and literal indices are therefore identity, and they prove the
  fixed-size writes in bounds.

  A run of at most 32 literals is copied as one 32-byte chunk (`CURSOR_WILD`,
  the destination's slack). The reference copies 16 bytes there and
  wildcopies the rest. A longer run, or one within 32 bytes of the input's
  end, is copied exactly. That copy is a `memcpy` call, which runs of 17-32
  bytes used to take.

  These cases keep the vector path:
  - dictionary entry points
  - stores sized for three-byte matches
  - partial blocks, until a store holds the destinations
  - every block that LDM handles outside the optimal parser.

  A cursor takes over the whole rest of its block. At most one cursor runs per
  block, and only the trailing literals may follow it. `ldm::block_compress`
  runs the finder once per segment and stores a long match after each one.
  Therefore it first calls `SeqStore::keep_in_vectors`, which holds until
  `reset`, and `compress_scan_adaptive` reads it through `may_use_cursor`.
  Versions 0.2.14 to 0.2.19 did not have this rule. A second run replaced the
  sequences of the first one, and the frame lost data (GHSA-5p53-vq4f-66pr).

  The promoted loop has its own `#[simd]` entry so the callback retains the
  selected target features. It scans with a local reborrow of the cursor
  (`SeqCursor::reborrow`), whose address never escapes. The compiler then
  keeps the reborrow's counts in registers. Through the caller's cursor, it
  stored both counts on every sequence (2026-10-29: 3 instructions per
  sequence on Silesia dickens). Exceptional lengths share one cold helper,
  and the common path tests both lengths with one bitwise OR.

```mermaid
flowchart TD
    Start[fast prefix block] --> Seg{cut into segments by LDM?}
    Seg -->|yes| Vec
    Seg -->|no| Full{128 KiB and min match at least 4?}
    Full -->|no| Vec[vector writer]
    Full -->|yes| Has{store has a FullBlock?}
    Has -->|yes| Direct[whole block on SeqCursor over it]
    Direct --> Counts
    Has -->|no| Probe[vector writer through 1024 sequences]
    Probe --> Boundary[finish match, hash insertions and repeat chain]
    Boundary --> Left{at least 64 KiB left?}
    Left -->|no| Vec
    Left -->|yes| Alloc[allocate and zero it, once per store]
    Alloc --> Copy[copy the vectors' entries into it]
    Copy --> Cursor[resume with SeqCursor over it]
    Cursor --> Counts[block's counts kept beside it until reset]
    Vec --> End[unchanged entropy coding]
    Counts --> End
```

The lazy-family no-dictionary loop uses block-relative `usize` positions
for its cursor, anchor, repeat checks and match counting. One source slice
ends at the logical block end. Conversion to global window indices happens
at search-table boundaries. Dictionary variants keep their separate window
adapters. Lookahead depths, cache updates and parsing heuristics are unchanged.

- `entropy` is the reference's FSE and Huffman encoders. It covers histogram
  counting, normalization, table building and the backward bit streams. It
  also covers the cost estimates used to choose between predefined, repeat,
  RLE and new tables.
  - `hist::count` counts inputs below 1500 bytes straight into the caller's
    table (`HIST_count_simple`) and larger ones with four interleaved
    tables (`HIST_count_parallel_wksp`). It counts literals (and the
    optimal parser's and FSE weights' inputs). Sequence code histograms
    come from `fill_codes`, read through `code_histogram`, which reports
    the largest code and count as `HIST_countFast_wksp` does.
  - `fse::CTable::build` takes the reference's branch-light spread when no
    symbol has the low-probability count, and sizes its scratch to the
    largest table it holds. Its state-table and spread loops mask indices
    (symbols below 64, positions below 512), which removes their bounds
    checks without changing any index.
  - `BitWriter` and the Huffman writer store each flushed word at
    `min(pos, end)` and leave `pos` unclamped. `close` reports "does not
    fit" when `pos` passed `end`, which is the reference's clamp result, but
    the store needs no bounds check.
  - `huf` packs each code with its length (`HUF_CElt`). The packed table is
    built per call, branch-free over the whole alphabet in the backend's
    feature context. Symbols the table does not describe pack to values never
    read. `huf` encodes with the reference's two-container, unrolled loop.
    The loop's shape depends on the table log and on whether the destination
    holds the tight bound. Every shape writes the bits the
    one-symbol-at-a-time writer writes (tested against it).

    Optimal-depth selection sorts and builds the unlimited tree once. Each
    subsequent depth trial restores leaf lengths from the unchanged
    internal-node heights before applying the reference's height limit. Table
    pricing, tie order and the selected depth are unchanged.

    `sort` (`HUF_sort`) places only symbols that occur. The reference puts
    absent symbols in the last bucket, so the others' positions do not
    change. The absent symbols' nodes keep the zero count and length of the
    cleared tree. `fill_from_tree` therefore clears the alphabet's lengths
    and writes those of the non-null ranks rather than reading every leaf.

    One array replaces the reference's start and cursor per bucket. After
    placement it holds each bucket's end, which is the next lower bucket's
    start, so bucket `n - 1` spans `rank[n + 1]..rank[n]`.

    The buckets from count 164 up are sorted by `HUF_simpleQuickSort` without
    recursion. The smaller side of each partition waits on a fixed stack of
    at most 28 byte-sized ranges. Short runs go through the reference's
    stable insertion sort. That sort is written out, because
    `slice::sort_by_key` would link a whole stable sort for runs of at most
    nine nodes. Order among equal counts is the reference's. Tests compare
    `sort` with a verbatim port of `HUF_sort` and the quicksort with the
    recursive one.
  - `sequences::encode` walks codes and sequences backwards, in batches of
    64 (`ENCODE_BATCH`) and two loops per batch:

    ```mermaid
    sequenceDiagram
        participant E as encode_on
        participant P as prepare (out of line)
        participant S as CState x3 (of, ml, ll)
        participant W as BitWriter
        E->>W: last sequence's extra bits, flush
        loop every batch of at most 64 sequences, last first
            E->>P: codes, sequences
            P-->>E: Pending records: extra word, three SymbolTransforms, width (stops before a sequence with 31 extra bits or more)
            E->>W: pending(): container, bit position
            E->>W: room::<520>(): the next 520 bytes of the destination, or a stack buffer near its end
            loop every record
                E->>S: advance(transform) x3: bits and count of each state
                E->>E: join state bits and extra word, add to the container, store 8 bytes at a masked position
            end
            E->>W: advance(bytes, container, bit position), or append(bytes, ...) from the stack buffer
            opt the batch stopped at a wide sequence
                E->>S: encode x3 through the writer
                E->>W: flush, 31 extra bits, flush, the rest, flush
            end
        end
        E->>W: flush the three states, close
    ```

    `prepare` gathers what depends on a sequence alone:
    - its extra bits as one word: literal length, match length, offset, from
      the least significant bit. `SeqCodes::extra` builds the word, and cuts
      the lengths with masks read from one byte-indexed table,
      `seq_store::EXTRA`.
    - the `SymbolTransform` each of its three codes selects.

    `prepare` is out of line (`#[inline(never)]`, with its own `#[simd]`
    entry) so that it does not share registers with the states its caller
    keeps across batches.

    The state loop then reads one 40-byte record per sequence and indexes only
    the three state tables. `CState::advance` returns a state's bits and
    their count without touching the writer. The three states' bits are
    joined on their own and added to the container with the extra word in one
    shift. The container is stored at a masked position (a sequence completes
    at most seven bytes) of the destination's next 520 bytes
    (`BitWriter::room`, then `advance`).

    Within 520 bytes of the destination's end the batch is packed into a
    stack buffer instead, which `BitWriter::append` copies out. Copying every
    batch that way cost about 1% of a level 1 call. The cause was that the
    copy's wide loads waited on the narrow overlapping stores that had just
    filled the buffer.

    The three states and the container stay in registers. Before, each
    state's value went through the stack on its chain of dependent table
    loads, and the writer's position advanced four times per sequence.

    A sequence with 31 extra bits or more, the reference's own bound, ends
    the batch before it. That sequence is encoded through the writer with two
    extra flushes. Flushes only move whole bytes out of the container, so
    where they fall does not change the stream. Bytes that do not fit are
    dropped while the position still advances, so `close` reports the
    overflow as it does for a flush. The test
    `fused_encoding_matches_the_reference_loop` checks every backend against
    a step-by-step port of `ZSTD_encodeSequences_body`. It does this at every
    batch boundary and at capacities around the stream's size.

    This stage was measured on silesia.tar through `mzstd_compress` (lzbench
    build, one pinned vCPU of a Ryzen 9 7950X VDS, 2026-11-12). It went from
    98 instructions and 22 cycles per sequence to 80 and 18. At level 1 that
    is 991M to 795M instructions and 227M to 179M cycles per call, for 9.9M
    sequences. The reference's `ZSTD_encodeSequences` takes 1069M and 256M.
- `literals::try_compress` reports a raw-literals fallback without copying
  the literals. If those raw bytes alone reach `block_size - min_gain`,
  entropy coding returns the raw-block decision immediately. This shortcut
  requires a destination large enough for the raw block. Smaller caller-owned
  buffers follow the reference's original capacity/error path. A block with
  no sequences can still use Huffman literals, so the Huffman attempt is kept.
- `presplit` (`ZSTD_splitBlock`, by fingerprint distance) chooses block sizes
  before match finding for the strategies that enable it. `split_block`
  (`ZSTD_compressBlock_splitBlock`) splits the sequences of a finished block
  for the ultra levels. `superblock`
  (`ZSTD_compressBlock_targetCBlockSize`) replaces both block paths when a
  target compressed block size is set (see
  [target compressed block size](target-block-size.md)). The entropy
  statistics it shares with `split_block` live in `block_stats`.

  `presplit::split_block` dispatches once per eligible full block to the
  encoder's selected backend. The splitter body stays out of line so the
  dispatcher does not retain a second fingerprint stack frame. The frame is
  released before match finding. `split_by_chunks` selects the instance
  compiled for the level's sampling rate and hash log (43/8, 11/9, 5/10,
  1/10), as `ZSTD_GEN_RECORD_FINGERPRINT` does. Each instance has a constant
  stride and hash indices that provably fit the table.

  Fingerprints hold their fixed 1024-entry event arrays on the stack. Chunk
  sampling needs two fingerprints, and border sampling at most three.
  Recording, comparison and accumulation touch only the active 256, 512 or
  1024 entries, with no fingerprint heap allocation.

  `fpDistance` uses signed 32-bit products and an unsigned 32-bit sum. Before
  each comparison at most fifteen 8191-event chunks have accumulated, and the
  incoming chunk has at most 8191 events. Each product is below 2^30 and the
  sum of absolute differences is below 2^31. Border samples have only 512
  events. These bounds preserve the reference's exact distance while allowing
  native integer SIMD arithmetic.

  The scalar and feature-enabled paths keep the reference's sample-count
  rounding, thresholds and split positions. Tests compare every backend with
  a plain reference loop and cover the largest chunk products.
- `split_block`'s `derive_splits_helper` (`ZSTD_deriveBlockSplitsHelper`)
  halves a range of sequences while the two halves' estimated sizes beat
  the whole. It stops at `MAX_NB_BLOCK_SPLITS` (196) splits both when it
  enters a range and, as in zstd 1.6.0, after the first half returns. A
  128 KiB block of 3-byte matches can fill the budget inside its first half.
  The midpoint is then not recorded, and the block's second half is not
  searched. 1.5.7 recorded the midpoint, and wrote past its split array.

  A chunk `[start, end)` (`ZSTD_deriveSeqStoreChunk`) keeps the long length
  only when `start <= pos < end`. 1.6.0 tightened the end bound from `<=`,
  which wrote the long length's code one past the chunk without changing a
  frame.

```mermaid
flowchart TD
    H["derive_splits_helper(start, end)"] --> C{"end - start < 300 or 196 splits?"}
    C -- yes --> R[return]
    C -- no --> E["estimate whole, first half, second half"]
    E --> W{"halves smaller?"}
    W -- no --> R
    W -- yes --> L["recurse into [start, mid)"]
    L --> F{"196 splits?"}
    F -- yes --> R
    F -- no --> P["record mid, recurse into [mid, end)"]
```
- After a block, `prev` and `next` swap (`confirm_block_state`) unless the
  block was stored raw or RLE. A raw or RLE block keeps the previous entropy
  tables and demotes repeat-mode state as the reference does.

```mermaid
flowchart LR
    PRE[eligible full 128 KiB block] --> PB["presplit: backend dispatch"]
    PB --> FP["stack fingerprints: sample, 32-bit distance, merge"]
    FP --> BC["choose block boundary"]
    BC --> MF
    MF[match finder] --> SS["SeqStore: vectors, or a promoted block's FullBlock"]
    SS --> FC["fill_codes(backend): codes + extra-bit counts + CodeCounts, one pass"]
    FC --> ST["build_statistics: code_histogram -> select_encoding_type / build_ctable"]
    FC --> EN["sequences::encode: batches of 64: prepare (extra-bit word, transforms), then FSE states + bit packing"]
    ST --> EN
    SS --> LIT["literals: hist::count, Huffman"]
    FC --> SB["split_block: extra bits from histograms x extra bits per code"]
```

Huffman table construction (`huf::CTable::build`) has the steps below.
`optimal_table_log` runs the same steps once and then only the height limit
per depth:

```mermaid
flowchart TD
    H["literal histogram"] --> C["count present symbols per bucket (exact below 165, log2 above)"]
    C --> P["suffix sums: rank[r] = start of bucket r - 1"]
    P --> L["place present symbols; rank[r] advances to the bucket's end"]
    L --> Q{"bucket from count 164 up with 2+ nodes?"}
    Q -->|yes| QS["quick_sort: Lomuto partitions, smaller side on a 28-entry stack, runs of 9 or fewer by insertion"]
    Q -->|no| T
    QS --> T["build_tree: unlimited lengths"]
    T --> M["set_max_height: limit to the table log"]
    M --> F["fill_from_tree: clear lengths, write present ranks, canonical codes"]
```

## Backend dispatch

The engine carries the compressor's `Backend`, a `fearless_simd::Level`
chosen once when the compressor is built. `Engine::with_backend` stores it
in `MatchState::backend` for the match finders. Dispatch happens once per
block at the top of each kernel, never inside a loop:

```mermaid
sequenceDiagram
    participant B as block::compress_block_internal
    participant F as fast / double_fast::compress_block[_ext_dict]
    participant K as compress_block[_ext_dict]_mls::<S, MLS>
    participant E as entropy_compress_internal
    participant H as huf::compress_1x / compress_4x
    participant Q as sequences::encode
    B->>F: ms (backend), seq store, rep, block
    F->>K: dispatch!(backend) then match min_match (4..=7)
    K-->>B: sequences, last literals
    B->>E: engine.backend
    E->>H: LiteralsSettings.backend -> Options.backend, dispatch!
    E->>Q: dispatch!(backend)
```

The kernels are `#[simd]` functions generic over the token. Their whole body
is therefore compiled with the level's target features (BMI2, LZCNT and so on
on x86-64). The reference's BMI2 builds of the Huffman and sequence encoders
are the same idea. The kernels use no vector types today. The scalar fallback
is `Backend::SCALAR` in the crate's tests, and every backend writes the same
bytes. `core::tests` and `core::stream_tests` compare every backend of
`Backend::available()` with the reference for levels -5..4, every minimum
match length, and the extDict variants.

## Match finders

| Strategy | Finder | Tables | extDict variant | dictMatchState variant |
| --- | --- | --- | --- | --- |
| fast | `fast` | hash | yes | `compress_block_dict_match_state` (tagged dictionary table) |
| dfast | `double_fast` | long hash, short hash | yes | `compress_block_dict_match_state` (tagged dictionary tables) |
| greedy, lazy, lazy2 | `lazy` hash chain, or row finder for windows above 16 KiB | hash, chain or tag rows | yes | `greedy_dms` .. `lazy2_row_dms` |
| btlazy2 | `lazy` with the DUBT binary tree | hash, tree | yes | `btlazy2_dms` (dictionary tree sorted by `ZSTD_updateTree`) |
| btopt, btultra, btultra2 | `opt` with the binary tree and price model | hash, tree, hash3, opt arrays | yes | `btopt_dms`, `btultra_dms` (also btultra2's) |

The dictMatchState variants run while a dictionary is attached
([dictionaries](dictionaries.md)). They search the block's own tables as in
the noDict variant, then the dictionary's tables. The dictionary's tables are
read in place through `BlockInput::dms` and translated to window indices by
`dictIndexDelta`.

Each variant is a separate monomorphization, so the noDict and extDict code
is unchanged. fast and dfast have separate kernels, the lazy finders have
`lazy_dms_generic`, and the optimal parser has its `DMS` const parameter. A
dms entry reached without a dictionary falls back to the noDict compressor.
These ported details differ from the noDict kernels:

- fast's step starts at `targetLength + !targetLength` and grows every 256
  bytes.
- A dictionary candidate is tried when the context's index is at or below the
  prefix start.
- dfast tries the dictionary's short table when its short candidate is not
  strictly inside the prefix.
- The dictionary's tagged tables are hashed with the context's minimum match
  and the dictionary's hash log plus 8.
- The lazy parser's repeat-offset checks may read the dictionary
  (`ZSTD_index_overlap_check`) without the saved-offset rotation.

`fast` and `dfast` are ported loop for loop but specialized the way the
reference's templates are:

- There is one instance per minimum match length (`ZSTD_GEN_FAST_FN`,
  `ZSTD_GEN_DFAST_FN`), so the hash width is a constant (`mem::hash_word`,
  `mem::hash_at`).
- `compress_block_mls` handles the repeat-offset setup and the saved-offset
  restore. Between them it calls `compress_scan` with a small `Scan` (dfast
  also a `Tables { long, small }`), which returns the trailing literals and
  the two repeat offsets.
- fast compiles in the hash widths of the default parameters for inputs above
  256 KiB with their match lengths. `compress_scan::<S, MLS, IN_PREFIX, HLOG,
  BRANCHY>` has instances for these `(MLS, hashLog)` pairs:
  - (6, 13): negative levels, and level 1 up to 128 KiB
  - (7, 14): level 1
  - (6, 16): level 2.

  The hash shift becomes an immediate and the table mask a constant, which
  frees two of the loop's registers. One test of the table's length before
  the loop proves the masked indices in bounds. Other parameters take the
  instance with the width read at run time (`0`).

  The defaults for inputs up to 128 and 256 KiB are (5, 12), (5, 13) and
  (6, 14). Their instances also compile in the window index of the scan's
  first byte (`ORIGIN`, the window's first index), with the select alone.
  They are taken only when the prefix starts the window (one-shot frames and
  a fresh context's first frame). Any other prefix runs the generic instance.
  Only the prefix loop is specialized.
- dfast compiles in the widths of its defaults too, as `(MLS, hashLog,
  chainLog)`:
  - (5, 14, 14): level 2 up to 256 KiB
  - (4, 16, 16): level 3 up to 256 KiB
  - (5, 17, 16) and (5, 18, 18): levels 3 and 4 above 256 KiB
  - (5, 16, 15): level 3 up to 128 KiB
  - (4, 17, 16): level 4 on 64 KiB.

  Each set is its own out-of-line `#[simd]` function
  (`compress_scan_widths`), called once per block. When the sets were inlined
  side by side into `compress_block_mls`, LLVM merged the instances back into
  one loop that loads the widths at run time. The tables are cut to
  `1 << hashLog` entries first, so the masks are constants. Other parameters
  run the inlined `compress_scan::<.., 0, 0>`.
- `IN_PREFIX` holds when the block starts in the prefix and both repeat
  offsets reach no further back than the prefix start from the block's first
  position. Every later repeat offset is then `ip - match` with the match in
  the prefix, so no read can go below the prefix. Positions become offsets
  from the prefix start, and the search loop drops the window base, the
  history pointer and its length. Otherwise the base-relative loop runs
  (`IN_PREFIX = false`).
- dfast, and fast while its table is still filling, test candidates without a
  branch on their validity (the reference's `ZSTD_match4Found_cmov` /
  `ZSTD_selectAddr`). While the table fills, stale and valid entries are
  about equally likely, which made the validity branch the finder's main
  source of mispredictions.

  fast clamps the candidate's offset into the history
  (`min(offset, len - 4)`), so its bytes load without a branch. The candidate
  matches only when its bytes equal the probed word and the clamp left the
  offset unchanged. Both conditions are folded into one value,
  `(bytes ^ word) | (offset ^ clamped)`, and tested once. When the conditions
  were written as two comparisons joined with `&`, LLVM turned the range test
  back into a branch on x86. That branch mispredicts as often as the validity
  branch the clamp replaced.

  dfast, and the dictionary variants, select between the candidate and a
  stand-in word picked by the probed word's low bit (`mem::matches32` /
  `matches64`, `DUMMIES`). The stand-in can never equal the probed word. In
  fast the clamp replaced that select, whose stand-in address and low-bit
  choice were rebuilt at every position. In dfast the clamp measured faster
  on single small blocks but slower on multi-block inputs (see the known
  gaps).
- dfast's prefix and base-relative loops take a `BRANCHY` parameter, chosen
  per block by `takes_branches(windowLog, hashLog, history)`. It depends on
  whether the window spans at least sixteen times the long table
  (`windowLog >= hashLog + 4`, level 3 above 1 MiB). If it does, a slot goes
  stale only if nothing overwrites it for a whole window. Candidates are
  therefore tested with branches (`mem::matches64_branchy`,
  `matches32_branchy`), which then predict well. Otherwise (level 4, small
  windows) the selects above remain.

  This is the choice ClickHouse's zstd fork makes
  (`useCmov = windowLog < hashLog + 4`). Both forms accept the same
  candidates, and the strict lower limit of the second long candidate at
  `ip + 1` is kept. Output is therefore unchanged in one-shot and streaming
  compression. On silesia.tar at level 3 the count went from 8582M to 8085M
  instructions per compression (zstd 1.5.7: 6489M). Level 4 was unchanged at
  8413-8415M. This was measured on one pinned vCPU of a Ryzen 9 7950X VDS
  with a native build, 2026-11-09.

  The window says what a block may reach, not what is there. A block
  therefore also needs `history`, the prefix before it, to span eight long
  tables (`BRANCH_HISTORY_TABLES`, 1 MiB at level 3) before it takes
  branches. Until then many slots are empty, or left by an earlier frame, and
  the range tests mispredict. A stream of unknown size has the level's whole
  window from its first byte, so without this condition every stream took
  branches however short.

  The table gives times in ms at level 3 on an i9-13900K (2026-12-15), for
  the code before and after this condition and for zstd 1.6.0. The inputs are
  Silesia files, and pieces are a file's first bytes:

  | input | before | after | reference |
  | --- | --- | --- | --- |
  | mozilla, 1.5 MB | 3.72 | 2.91 | 2.49 |
  | osdb, 1.5 MB | 5.05 | 4.23 | 3.99 |
  | samba, 1.5 MB | 4.43 | 3.77 | 3.71 |
  | dickens, 1.5 MB | 6.78 | 6.50 | 6.56 |
  | xml, 1.5 MB | 3.42 | 3.18 | 3.10 |
  | mozilla, 6 MB | 14.97 | 13.94 | 13.16 |
  | samba, 6 MB | 15.21 | 14.35 | 13.75 |
  | dickens, 6 MB | 26.43 | 26.58 | 26.69 |
  | all twelve files, 212 MB | 657.4 | 652.4 | 635.7 |
  | mozilla, 1.5 MB, streamed | 3.26 | 2.42 | 2.08 |
  | dickens, 1.5 MB, streamed | 6.83 | 6.55 | 6.70 |
  | Alice (152 KB), streamed | 0.717 | 0.630 | 0.636 |

  Streamed inputs go through a session 64 KiB at a time without a declared
  size. Generated text is the exception: 1 MiB of `corpus::text` streamed
  took 2.12 ms with branches and 2.21 with selects.

  The seven 6 MB pieces took these times in all, by the minimum history:
  - no minimum: 113.7 ms
  - two tables: 112.8 ms
  - four tables: 111.8 ms
  - eight tables: 111.1 ms
  - twelve tables: 111.4 ms
  - selects alone: 111.5 ms. Selects alone lose the 212 MB case (667 ms).
- Like the reference, fast and dfast prefetch the input at `ip1 + 64` and
  `ip1 + 128` whenever the step grows (`mem::prefetch_l1`, through the
  `branches` crate). The reference's per-position `ip + 256` on aarch64 is
  not ported, because it measured 1-4% slower on the M5.
- dfast's prefix loop calls `mem::count_behind_simd`, whose tests of the
  first two words are always inlined. Every match there lies behind its
  position, so one range test covers both sides. dfast's dictionary loops
  call `mem::count_at_simd`, with one inlined word. The 128-byte scan behind
  both functions stays out of line.

  With one inlined word, a match of 9 to 16 bytes paid for the call and the
  scan's set-up. Columns of 64-bit integers and 128-bit decimals have such
  matches, the zero bytes of one value. They spent 5% of the level 3
  instructions there.

  The prefix loop's repeat offsets are `usize` inside the scan, which saves
  LLVM a second copy of the first one. Its hash slots come from
  `Slots::{long, small}` (always inlined, widths as const generics), because
  closures that LLVM left out of line reloaded the compiled-in widths from
  memory.
- After a match, dfast's prefix loop computes the forward end before the
  backward extension. It loads the word at that end with its long-table slot
  (`Slots::ahead`), and prefetches both candidates when the widths are
  compiled in. The catch-up loop and the sequence store follow, and the next
  search starts from the carried word and slot. The slot is read again after
  the complementary insertions, so their writes are seen. The
  success of this load is the reference's `ip <= ilimit` test, also after
  each immediate repcode.

  The kernel is bound by the latency after each mispredicted match. The early
  load took the kernel's work off the next search's load chain, and made text
  2-3% faster with 2% more instructions.

  The two prefetch hints have two restrictions:
  - They go to candidates inside the searched bytes only (`hint_offset`). A
    reused context keeps its tables while indices continue, so an entry may
    be an index below the prefix, left by an earlier frame. Such an index
    wraps to an offset near 4 GiB. A hint at it walks the page tables for an
    address that is rarely mapped. Such an entry hints at the position being
    read instead.
  - They are left out while the history and block are at most 128 KiB
    (`PREFETCH_MIN_HISTORY`), which is still in the cache.

  Both restrictions matter where one context writes a frame per small buffer,
  since most entries are then stale. A columnar writer does this (Arrow IPC,
  a spill file: a frame per column buffer of 32 to 128 KiB). On the buffers
  of DataFusion's spill benchmark the level 3 search took 20% fewer cycles
  without the stray hints, and 5% fewer again without any. This was measured
  on a Threadripper PRO 3975WX (2026-12-04, `frames/columns` in
  `benches/compress.rs`).
- fast's prefix loop switches to branches (`BRANCHY`,
  `mem::matches32_branchy`) for a block whose history before it is at least
  four times the table's size (`4 << hashLog` bytes). The first branch tests
  whether the word is inside the history, and the second whether it equals
  the probed word. The table's entries are then almost all inside the window
  and rarely match. Both branches therefore predict well, and the select's
  stand-in costs more than they do.

  On the first 20 MB of `silesia.tar` this made levels -5, -1 and 1 8-10%
  faster. On Alice (152 KB) the branches alone were 4-7% slower, and the
  per-block choice 0-3% faster.
- dfast's loop holds `&Cell<u32>` references to the hash slots it will write,
  which removes the bounds check on a table index carried across iterations.
  fast's loop holds none. It reads a position's candidate and writes the
  position's index into the slot in one step (`enter`, `Cell::replace`). It
  does this for `ip0` and `ip1` together, where a search starts and each time
  the loop's exit test has passed:

  ```mermaid
  sequenceDiagram
      participant L as fast search loop
      participant T as hash table
      participant S as src
      L->>S: probe_pair(ip0, step): windows at ip0 and ip2 (exit test)
      L->>T: enter(word at ip0, index ip0): candidate0
      L->>T: enter(word at ip1, index ip1): candidate1
      loop until a match
          L->>S: repcode at ip2, bytes of candidate0, bytes of candidate1
          alt repcode or candidate0 matches
              L-->>L: match, nothing left to write
          else candidate1 matches
              L->>T: slot of ip2 = ip2, if step <= 4
          else none
              L->>S: probe_window(next ip2): exit test first
              L->>T: enter for the new ip0 and ip1
          end
      end
  ```

  The reference reads a position's slot and then writes it, with no other
  table access in between. It reads `ip0`'s slot before a search and writes
  it when the search starts. It reads and writes `ip1`'s slot after `ip0`'s
  candidate failed. Where a repcode or `ip0`'s candidate ends the search
  first, it writes `ip1`'s slot all the same. A read and write in one step
  therefore leaves the table as the reference does.

  There is one read that no write follows: the read of the next `ip0`'s slot
  before a failing exit test. That read is why the exit test comes first
  here.

  The loop then carries two candidates instead of a candidate, a slot
  reference and a hash. The matches write nothing to the table themselves,
  and both candidates' bytes load side by side. On silesia.tar (2026-11-12)
  this executes 2.3% fewer instructions per call at level 1, 1.5% at level -5
  and 1.0% at level 2. The search loop went from 58 to 53 instructions per
  two positions.
- The exit tests share their bounds checks with the loads they guard. fast
  fetches the window at `ip2` with one 10-byte range check that is also its
  `ip2 + 1 < ilimit` test (`mem::probe_window`, `probe_pair`). dfast's 8-byte
  load at `ip1` (`mem::try_load64`) is its `ip1 <= ilimit` test.
- After a match, fast does these steps:
  - It extends backwards with the reference's loop over single bytes. The
    loop rarely takes a step, and cutting two slices first cost four bounds
    tests per match.
  - It compares the first two words of the forward length inline with one
    bounds test (`mem::count_behind_simd`). The match lies behind the
    searched position, so its sixteen bytes are inside the input whenever the
    position's are.
  - It reads `ip0 - 2` once for both the hash insert and the first repcode
    compare.

  A third of the matches outlast the first word, and most of those end in the
  second word. The out-of-line scan took about 50 instructions to find that
  end.

  The two words are loaded and compared as two scalar words, not as one
  sixteen-byte value. The match's length decides where the next search
  starts, so this count is a link of the chain from one match to the next
  candidate. Written over a `u128`, the count compiled to a vector XOR whose
  result reached a general register later. The scalar words took level 1 from
  616 to 637 MB/s and level -5 from 869 to 900 (2026-11-12, silesia.tar
  through `mzstd_compress`, eight interleaved rounds).
- The extDict variants use the same prefix offsets, and read only candidates
  below the prefix from the external segment by window index.

  fast's variant (`compress_block_ext_dict_mls`,
  `ZSTD_compressBlock_fast_extDict_generic`) addresses a candidate through
  `locate`. This function picks the slice holding the candidate without a
  branch (`select_unpredictable`, the reference's `idxBase` select). The
  slice is the external segment from `dict_start_index` up to the prefix, or
  `src` from `base`. `locate` adds that slice's origin as a masked
  difference. When the origin was selected together with the slice, LLVM
  turned the origin back into a branch.

  `segment_matches` clamps the offset to the slice's last whole word and
  folds the range test into the word comparison. A stale entry below
  `dict_start_index` therefore wraps to an out-of-range offset and is
  rejected, as the reference's `idx >= dictStartIndex` test rejects it.
  Offset matches extend backwards inside the selected slice. Matches starting
  in the external segment are counted out of line (`count_from_ext`,
  `ZSTD_count_2segments`). An external segment shorter than one word never
  matches.

  dfast's variant (`double_fast::compress_block_ext_dict_mls`,
  `ZSTD_compressBlock_doubleFast_extDict_generic`) looks its table entries up
  the same way. `locate` selects `src` or the external segment from
  `dict_start_index + 1`, the first index a candidate may have
  (`matchIndex > dictStartIndex`). `fast::segment_matches` and
  `segment_matches64` compare the short and the long word there. A long word
  needs eight bytes, so a segment shorter than that holds no candidate. The
  tables can hold none for it either, since a position is entered only with
  the eight bytes that follow it.

  Repeat offsets keep their own branch, which predicts well. A match inside
  the prefix counts its first two words inline (`count_behind_simd`). A match
  that starts in the external segment is counted out of line
  (`count_from_ext`). The closures hold copies of what they use, so nothing
  they capture is read back from memory in the loop.

  A stream longer than its window spends most of its time in this variant.
  The buffer wraps once per window, and every block is searched this way
  until the window has left the old segment. These are times in ms before,
  after and for zstd 1.6.0 (i9-13900K, 2026-12-15). The inputs are the first
  6 MB of Silesia files, streamed 64 KiB at a time at level 3:
  - mozilla: 17.2, 16.1, 13.7
  - osdb: 22.6, 21.5, 19.6
  - samba: 16.8, 16.1, 15.4
  - nci: 9.27, 9.01, 8.62
  - dickens: 30.2, 29.8, 28.6.

  Branch misses over twelve passes of mozilla fell from 8.0M to 4.6M.
- Literals go to the sequence store through `SeqStore::store_seq_from`, which
  copies a run of at most 16 bytes as one fixed chunk (`ZSTD_copy16`) and
  cuts the excess. fast's and dfast's prefix loops use a local
  `store_seq_wild` instead. It appends the 16-byte chunk straight from the
  input without the stack copy and overflow test. The same body in
  `store_seq_from` made fast 2.3% faster but dfast 1.3-1.6% slower, so the
  shared store keeps its form.

dfast's match tail:

```mermaid
sequenceDiagram
    participant S as search loop
    participant M as match tail
    participant T as tables / seq store
    S->>M: match found (start, forward length)
    M->>T: ahead(end): word, long slot, prefetch both candidates
    M->>M: catch-up (backward extension)
    M->>T: offsets, store_seq_wild
    M->>T: complementary insertions (curr + 2, end - 2, end - 1)
    loop immediate repcode while the word matches ip - offset_2
        M->>T: store_seq_only, slots at ip, try_load64(new ip)
    end
    M->>S: word and long slot of the next position (none past ilimit)
```

```mermaid
flowchart TD
    A[compress_block_mls: rep offsets, saved offsets] --> B{block in prefix and reps within it?}
    B -- yes --> W{"default (MLS, hashLog[, chainLog])?"}
    W -- yes --> CW["fast: compress_scan with constant widths (and ORIGIN when the prefix starts the window); dfast: compress_scan_widths, out of line"]
    W -- no --> CR["compress_scan with run-time widths"]
    CW --> Y{"fast: history >= 4 << hashLog? dfast: windowLog >= hashLog + 4 and history >= 8 << hashLog?"}
    CR --> Y
    Y -- yes --> C1["BRANCHY: validity branch, then compare"]
    Y -- no --> C2["fast: offset clamped into the history, match only if unclamped; dfast: stand-in word if invalid"]
    B -- no --> D["compress_scan::<.., false, ..>: offsets from the window base, clamp or stand-in"]
    C1 --> E["probe: window load = exit test; fast: enter (read candidate, write index) for ip0 and ip1; dfast: hash slots as Cell refs"]
    C2 --> E
    D --> E
    E --> F{"candidate word == probed word?"}
    F -- no --> E
    F -- yes --> G["extend back, count forward, store_seq_from (fast: store_seq_wild), insert hashes, repcode loop"]
    G --> E
    E -- window load fails --> H[trailing literals, rep offsets]
```

Match lengths (`mem::count_slices`, behind `Mem::count`/`count_with`)
compare the first word inline with an XOR and a trailing-zero count. Out of
line, `count_long` does these steps:

- It compares words up to 32 bytes, where most matches end.
- It skips equal 32-byte chunks (their XORs OR-ed in vector registers).
- It finds the difference a word at a time, and finishes with one word that
  ends at the limit.

Run-length inputs, whose matches span whole blocks, spend their time there.

Fast/dfast and lazy search use `mem::count_slices_simd` in the
already-selected backend. It has the same short-word path, then 128-byte
chunks and a 32-byte cleanup loop. The XOR/OR reduction auto-vectorizes to
four AVX2 registers and one `vptest` per 128 bytes. The first differing chunk
is resolved in byte order with words, and every load stays inside both
windows. The feature-entry wrapper is inlined, while the scan stays out of
the candidate loop.

`block::is_rle` (`ZSTD_isRLE`) decides whether a compressed block is
re-emitted as an RLE block. It compares `src[1..]` with
`src[..src.len() - 1]`, because equal adjacent bytes imply a constant run.
Slice equality delegates the bulk scan to the platform comparison
implementation.

### Lazy finders and SIMD dispatch

`lazy` holds one parser (`lazy_generic`, and `lazy_ext_generic` for an
extDict window) driving three searches. It is the only finder that uses the
engine's [`Backend`](../src/backend.rs) so far. The engine copies its backend
into `MatchState::backend` before each block (`block::build_seq_store`).
Each block compressor (`lazy::greedy_row`, `lazy::btlazy2_ext`, …) runs
`fearless_simd::dispatch!` once on it. Everything below that dispatch is
generic over the `S: Simd` token and runs with that level's target features.
The dispatch happens once per block, never per position.

```mermaid
sequenceDiagram
    participant B as block::build_seq_store
    participant E as lazy entry (e.g. lazy2_row)
    participant P as lazy_generic::<S, RowHash<MLS, SLOTS>, 2>
    participant F as RowHash::find
    participant R as row_find_best_match::<S, MLS, ROW>
    participant K as kernels (row::match_mask, count)
    B->>E: ms (backend set), seq_store, rep, block
    E->>E: dispatch!(ms.backend) once
    E->>E: row_block!: (mls, row_log) once
    E->>P: concrete token S, concrete row search
    loop every searched position
        P->>F: ip
        F->>R: row_find_best_match::<S, MLS, SLOTS>, chosen once per block
        R->>K: tag compare, match lengths
        R-->>P: length, offset
    end
    P-->>B: trailing literals
```

The parser is specialized on its search (the `Search` trait: `HashChain`,
`BinaryTree`, `RowHash`) and on its depth (greedy 0, lazy 1, lazy2 2). The
searches are specialized on the minimum match (4, 5 or 6) and the row finder
on its row size (16, 32 or 64 slots). The hash chain and the binary tree
pick their specialization with one `match` per call, as `ZSTD_searchMax`
does.

The row finder (`RowHash<MLS, SLOTS>`) is chosen once per block instead
(`row_block!`, inside the backend's dispatch), so each prefix-only and
extDict parser inlines a single row search. When every call site inlined all
nine row searches behind a `match`, the parser kept their state live and
branched on the parameters at every position. On Alice that made lazy2 levels
1-2.5% slower, with 6-8% more mispredicted branches in Callgrind's model. The
dictMatchState parsers keep the per-search choice (`RowHashAny`).
Specializing them too would add about 600 KB of code for parsers that run
only with attached dictionaries.

The row and hash-chain searches are inlined into the parser. The binary tree
stays out of line behind `#[fearless_simd_macros::simd]`, which measured
fewer instructions. Candidate loops are specialized on whether the window has
an external dictionary (`EXT`), so the prefix-only case has no segment test.

Kernels, all safe code:

| Kernel | Reference | What it does |
| --- | --- | --- |
| `lazy::row::match_mask` | `ZSTD_row_getMatchMask` | One `u8x16`/`u8x32`/`u8x64` compare of a tag row with the tag, `to_bitmask`, then a rotation so bit 0 is the row's head. NEON has no `movemask`, so 16-slot rows on NEON instead narrow the compare to four bits per slot (`vshrn` by four in a `fearless_simd::kernel!`, the reference's `ZSTD_row_getNEONMask`). `Matches::pop` turns a group back into a slot. |
| `lazy::count::count`, `common_run` | `ZSTD_count` | Window adapters for the shared `mem::count_slices_simd` word and vector scan described above. |
| `Ctx::tree_step` | `ZSTD_count` + byte compare in the DUBT | Without an extDict, one 8-byte load per side gives both the common length and the two bytes that order the runs. |
| `Probe` | `MEM_read32(match + ml - 3) == MEM_read32(ip + ml - 3)` | Cuts the searched window once per search (to the block end, which can precede the prefix end under LDM). Keeps its probe word until `ml` changes. |

The row search keeps the reference's two phases. It collects the candidates,
inserts the searched position, and then measures the candidates. A single
fused pass gives identical output but measured 15-20% slower. The reason is
that collecting first lets the candidates' loads overlap.

Row tables are viewed as `&mut [[u8; ROW]]` and `&mut [[u32; ROW]]`, cut to a
common row count. One check of the row number therefore covers both, and slot
indexes are masked.

Per block the parser builds the search's state (`Search::State<'t>`, from
`Search::state(ms, ctx)`). It keeps `lazy_skipping` locally, and stores it
back into the match state at the block's end. The row finder's `RowState`
holds:

- the tag and slot tables, viewed from their first 64-byte boundary plus
  the current view's offset (`aligned_rows`)
- the hash cache, a local `next_to_update` written back on `Drop`, the
  precomputed hash bits, low-limit inputs and number of attempts
- a persistent 64-entry candidate buffer, so no row-sized array is zeroed
  per search.

`MatchState` gives the tag and slot tables 64 extra entries in row mode, and
`ROW_TABLE_SLACK` (64 plus seven view steps) from `ROW_VIEW_MIN` (2^14)
entries on. Smaller tables keep one view, since tiny inputs allocate and zero
them on every call. There the views' slack made a 44-byte level 5 call 5-8%
slower.

glibc returns large blocks 16 bytes past a page. Without alignment, half of
the 32-byte tag rows therefore crossed a cache line and every 128-byte slot
row spanned three. The reference's workspace aligns them to 64 bytes. Moving
the view cannot change a frame. A search only follows entries written since
indices were last invalidated, and older ones fall below `lowLimit` and end
the walk as zeros would.

The update loop cuts the words once for the whole range and walks them with
`windows(8)` (a cold per-index fallback covers the end). It steps the row
head through a 256-entry constant table per row size, instead of the wrap the
compiler turned into a branch. The tag mask clears slot 0 before rotating, so
collection has no per-candidate head test. When the attempts reach the row
size, the loop keeps no attempts counter. Each collected candidate is
prefetched (`PREFETCH_L1(base + matchIndex)`), as the reference does.

`best_prefix_candidate` measures prefix candidates. It compares the probe
word against a prefix slice shifted by the best length, the first eight bytes
inline. It stops when the next probe word would leave the block.

btlazy2's DUBT inserts nodes from one cut word slice and writes each node
pair in one store. Prefix tree walks use `TreeRun`, which cuts the run once
and counts up to four words inline, ordering the runs with a byte-swapped
compare. Longer runs continue in `long_tree_step`, out of line, with the
vector scan. Word-at-a-time counting made levels 13-15 on 1 MiB of repeated
bytes 18% slower, because the matches of run-length input span whole blocks.

`TreeLinks::descend` picks the side with a branch, as the reference does. It
writes the dummy link to a `NO_LINK` sentinel, so its write check doubles as
the bounds check. The side is close to a coin flip, but the walk is a chain
of dependent cache misses. A predicted branch starts the next node's load
before the byte comparison that picks it resolves, where a
`select_unpredictable` made every step wait for that comparison.

On the first 5 MB of Silesia (`silesia.tar`) the branch made level 13 17% and
level 15 21% faster than the select. Both are as fast as the reference. The
optimal parser's walk measured the same (see
[optimal parser](optimal-parser.md)). ExtDict walks use `Ctx::ext_tree_step`.

```mermaid
flowchart TD
    A[row_find_best_match ip] --> B{lazy skipping?}
    B -- no --> C[row_update: insert next_to_update..ip via the hash cache, prefetching the rows hashed 8 positions ahead]
    C --> D[hash of ip from the cache]
    B -- yes --> E[next_to_update = ip; hash ip directly]
    D --> F[match_mask: SIMD tag compare, rotate by head]
    E --> F
    F --> G[collect slots newest first, skip slot 0, stop below low_limit or after nb_attempts]
    G --> P[prefetch each candidate]
    P --> H[insert ip into its row]
    H --> I{ext window?}
    I -- no --> J["best_prefix_candidate: shifted probe word, first 8 bytes inline, count"]
    I -- yes --> K["best_candidate::<S, true>: extDict candidates via count_2segments"]
    J --> L[ml, offset]
    K --> L
```

With an attached dictionary, `lazy_dms_generic` drives the same searches
through `Search::find_dms`. That function spends the attempts the context's
search left on the dictionary's tables:

```mermaid
sequenceDiagram
    participant P as lazy_dms_generic::<S, M, DEPTH>
    participant F as M::find_dms
    participant C as context search (hc / row / DUBT)
    participant D as DictCtx (dictionary tables, index_delta)
    P->>P: repeat offsets, reading the dictionary below the prefix
    P->>F: ip
    F->>C: search the block's own tables
    C-->>F: best match, attempts left
    F->>D: hash chain / row (unsalted, dictionary row bits) / ZSTD_DUBT_findBetterDictMatch
    D-->>F: better match with the remaining budget
    F-->>P: length, offset
```

`DictCtx` is built once per block from `BlockInput::dms`: the dictionary's
tables (row tables through `aligned_range`), its bytes, bounds and
`index_delta`. btlazy2 stops searching the dictionary when the context's
walk reached the block end (the reference zeroes `nbCompares`). The other
searches always continue into it.

Every backend in `Backend::available()`, including the scalar fallback that
unit tests add, must produce the reference's bytes. `lazy::tests` checks
levels 5–15, every search specialization, the extDict variants, and LDM
sub-blocks on each backend against `zstd_ffi::oracle`. The kernel tests
compare `match_mask` and `count` with scalar references at every row head
and at vector and word boundaries.

`opt` is the optimal parser. It does these steps:

- It collects every match at each position (`get_all_matches` with a
  `MatchQuery`).
- It prices literals and matches from the current statistics (`OptState`).
  These are initialized from the previous block or, for btultra2's first
  block, by a throwaway first pass.
- It backtracks the cheapest path.

LDM candidates enter as extra matches. `opt` dispatches to the block's SIMD
backend (`BlockInput::backend`) once per block and specializes the tree
search by minimum match length. It keeps its prices in tables patched as the
statistics change (see [Optimal parser](optimal-parser.md)).

`ldm` is long distance matching. A gear rolling hash (`ldm_geartab`) samples
positions, and a bucketed table stores them. Matches found far back become
raw sequences that `block_compress` interleaves with the regular finder's
output. The finder then runs several times per block, so the block's sequence
store stays in its vectors (`SeqStore::keep_in_vectors`). LDM keeps its own
window (`LdmState::window`) over the same segments. It takes the backend as an argument of `generate_sequences` and counts match
lengths with the optimal parser's kernels (`opt_count`).

## Streaming

`stream::Stream` is `ZSTD_compressStream2` in buffered mode on top of the
engine.

```mermaid
stateDiagram-v2
    [*] --> Init
    Init --> Load: first call (init with pledged size and operation)
    Load --> Load: copy input into in_buff until a block is full
    Load --> Flush: block compressed into out_buff (or straight into output)
    Flush --> Load: out_buff drained, frame continues
    Flush --> Init: out_buff drained after the epilogue
    Load --> Init: End shortcut (whole remaining input compressed directly)
    Init --> Init: reset_session on error
```

The input buffer is a ring of window size plus one block. Blocks are taken
from it, so its wrap-around is what makes the engine see an extDict.

The reference has a shortcut with these conditions:

- The call is an `End` call.
- The input buffer is empty.
- The output has room for `compressBound` of the remaining input.

When they all hold, the input is compressed straight from the caller's memory
into the caller's output. The shortcut changes the bytes, and mzstd
reproduces it.

A first call that is already `End` also pledges the input size, so the header
records it. The public session rejects that call first when its length
contradicts a declared size (see [compressor](compressor.md#sessions)).
`StreamStep` reports bytes consumed, produced and still buffered.

## Destinations

The engine writes frames through `output::Output::prepare(position,
needed)`, which returns the writable tail at `position`. `needed` is the
largest amount the next write can take (a frame header, `compressBound` of
the next block, the epilogue). `SliceOutput` returns the caller's exact tail.

`VecOutput` and `UninitOutput` initialize only up to
`min(position + needed, limit)`. The encoder therefore sees either at least a
block's bound or the exact remaining capacity. In these two cases its
capacity checks behave as with the whole slice. `UninitOutput` keeps a
`borrowed_buf::BorrowedBuf` over the caller's `MaybeUninit` bytes. It zeroes
the buffer's filled prefix forward and hands out `filled_mut()[position..]`,
so no `unsafe` code is involved and each byte is zeroed at most once per
call.

`Stream::compress` is generic over `output::Destination`, implemented for
`[u8]` and `[MaybeUninit<u8>]`. Its `tail(at)` is the `Output` for blocks
written straight to the caller (the shortcut and `direct` blocks), and
`put(at, bytes)` copies what was compressed into `out_buff`. The `[u8]`
instance compiles to the code the stream had before the abstraction.

```mermaid
flowchart TD
    Call["Stream::compress(output: &mut D)"] --> Path{block path}
    Path -- "End shortcut or direct block" --> Tail["output.tail(op): Output"]
    Path -- "otherwise" --> OutBuff["SliceOutput(out_buff)"]
    OutBuff --> Put["Flush stage: output.put(op, out_buff[..])"]
    Tail --> Kind{D}
    Kind -- "[u8]" --> Slice["SliceOutput: exact caller tail"]
    Kind -- "[MaybeUninit u8]" --> Uninit["UninitOutput: zero up to position + needed, then filled tail"]
    Slice --> Engine["Engine::compress_end_to / compress_continue_to"]
    Uninit --> Engine
```

## Errors

`CoreError` mirrors the reference's error codes the encoder can raise
(`dstSize_tooSmall`, `srcSize_wrong`, `stage_wrong`, parameter errors, table
construction failures). It never leaves the crate, because
`EncodeError::from_core` maps it. Sessions turn an unexpected
`DstSizeTooSmall` into `EncodeError::Internal`, because their internal
buffers are always large enough.

## Invariants

- Indices are `u32` and wrap exactly as in C. `Addr` arithmetic is `i64` so
  that "pointer below the segment" states exist without overflow.
- Every table read is bounds-checked (safe Rust only). A bounds failure would
  be a panic, so the fuzz targets and differential tests double as checks
  that the reference's index invariants hold here too. Some indices are
  masked to their table size instead (finder hash tables, FSE state and
  symbol tables, Huffman tree nodes). There the mask is the identity for
  every index the reference's invariants allow.
- Kernels never re-detect the SIMD level. The backend is fixed when the
  compressor is built and dispatched once per block.
- Parameters are validated before `begin`. The core assumes they are in
  range.

## Known gaps

- dfast's extDict search is a plainer port than its prefix search: no
  compiled-in table widths, no cells for the slots it will write, no hints.
  Streams longer than their window run mostly through it. At level 3 they are
  4-17% slower than the reference, where one-shot compression of the same
  bytes is 0-10% slower. Measured on 2026-12-15 with the first 6 MB of
  Silesia files, 64 KiB at a time:
  - mozilla: 16.1 ms against 13.7
  - osdb: 21.5 against 19.6
  - samba: 16.1 against 15.4
  - dickens: 29.8 against 28.6.

  The port and the reference take the same branch and cache misses there, but
  the port executes a third more instructions. Compiling the widths in
  changed its instruction count by 2% and was not kept.
- These counts were measured on 2026-11-12 (same host and lzbench build,
  silesia.tar, exact instruction counts and sampled cycles per
  `mzstd_compress` call). They are for the code after four changes:
  - the batched sequence encoder
  - the cursor for pre-split blocks
  - the second inline count word
  - the search loop that enters `ip0` and `ip1` together.

  The counts are:
  - Level 1 executes 5049M instructions against the reference's 4965M (5464M
    before).
  - Level -5 executes 3442M against 3311M (3840M before).
  - Branch misses (16.3M against 16.7M) and first-level cache misses (139M
    against 140M) are the same.

  What is left is the `fast` finder's path from a match to the next search.
  That path reloads and stores about 25 values and tests about a dozen
  bounds.
- The finder's time follows a chain, not its instruction count. From one
  match to the next the processor waits on these items:
  - the forward count's two loads
  - the word at the position where the match ends
  - the hash of that word
  - the table entry
  - the candidate's bytes
  - the compare and, when the candidate matches, the mispredicted branch.

  Removing 2.3% of a level 1 call's instructions from the search loop changed
  its speed by nothing measurable. Taking a vector register out of the
  forward count made it 3.5% faster. The changes below were measured and
  rejected on that basis (2026-11-12, silesia.tar, eight interleaved rounds
  unless noted):
  - The forward count before the backward extension, from the position the
    search stopped at. It was tried in three forms:
    - one count between two matches on the kind of match
    - a count in each arm
    - the two words loaded early and handed to the count.

    Each put about 21 more instructions on every match (level 1: 5049M to
    5256-5307M) and compressed 1-3% slower.
  - A prefetch of the next search's candidate as soon as the match's length
    is known, from an early read of the table. There was no change (level 1
    615 against 611 MB/s, level -5 860 against 857). The reason is that the
    out-of-order window already reaches the real loads by the time the count
    is done.
  - The byte before each probed position carried in the probe window, so the
    backward extension's first step needs one bounds test. It executed 0.7%
    fewer instructions at level -5 and none fewer at level 1. At level 1 the
    search loop then reloaded its source pointer and length from the stack,
    and was 2.6% slower.
- These changes outside the finder were rejected the same day:
  - Counting codes into two alternating histograms in `fill_codes`. It took 4
    more instructions per sequence and no fewer cycles, because the loop is
    not bound by its increments.
  - Skipping the sixteen compared bytes before the out-of-line count. It took
    15M more instructions at level 1 from the changed register allocation.
  - The sequence encoder as one loop or as two loops over the code and
    sequence slices. It took 98-110 instructions per sequence. With the
    writer or four slice pointers live, the compiler kept two of the three
    states on the stack.
- At levels 5 to 12 the row finder executes the reference's instruction
  count (level 8: 32.51G against 32.38G per call). It has 5% more branch
  misses (131M against 125M). On 2026-11-12 lzbench measured 0.976, 0.990 and
  1.049 of the reference's speed at levels 5, 8 and 11. These values are
  within that host's run-to-run spread.
- Another measurement is from 2026-11-08 (one pinned vCPU of a Ryzen 9 7950X
  VDS, native builds, lzbench master on silesia.tar, five interleaved
  repeats). Levels 3, 5 and 8 compress at a median 0.950, 0.963 and 0.962 of
  zstd 1.5.7's speed, with single runs from 0.915 to 1.05. At level 8 the
  instructions, branch and cache misses per call are within 1-4% of the
  reference's (32.56G against 32.38G instructions per silesia.tar call). The
  row finder's cycles vary by up to 25% between runs on that host.

  The `dfast` loop executes about 60 instructions per searched position
  against the reference's 45. On mozilla (1 MiB, level 3) the whole loop
  takes 23.95M against 16.16M instructions, and 9.56M against 7.53M cycles.
  About fifteen of the instructions per position have these causes:
  - stack traffic
  - loads of the input's length for each word's bounds test
  - the repcode read's own bounds test.

  Running full `dfast` blocks on the `fast` levels' `SeqCursor` removed only
  0.7-3.9% of the instructions and no cycles, and was not kept. One fixed
  stand-in was rechecked the same day, with the range test joined to the
  equality (`loaded == word && inside`, as `ZSTD_selectAddr` compares). It
  cut 1.3% of the instructions but cost 32% more cycles, since LLVM again
  tested the range with its own, mispredicted branch.
- `fast` on inputs above 256 KiB (Silesia, levels -1 and 1) runs at a
  median 0.939-0.945x the reference, 0.93-0.96x on text. These numbers are
  from a Silesia run of 2026-10-30 on a Ryzen 9 7950X, since replaced by
  [lzbench](../docs/benchmarks/lzbench-2026-11-12.md).

  The `fast` search loop costs about the reference's instructions per
  position. A match costs about 127 instructions against the reference's 91
  (Silesia dickens, level 1). Of these, about 25 load and store values the
  loop cannot keep in registers and about 12 are bounds tests. Two changes
  were rejected:
  - one span for the two hash inserts after a match (no fewer instructions)
  - constant hash widths for reused contexts (level -5 3-6% slower).

- The lazy no-dictionary loop's block-relative positions (`lazy_generic`)
  trade incompressible inputs for text. These results are against the main
  branch's absolute positions:
  - Alice with reused contexts at the row levels 4-9: 1-2% faster (0.7%
    cold)
  - cyclic Alice: 0.4-1% faster
  - random data at levels 7-10: 2-11% slower (random 64 KiB level 10 11%,
    2026-10-30, paired against the main branch).

  The instruction counts match within 1.2%. The extra cycles are register
  pressure from the five inlined `count_at_simd` calls, which spill the
  loop's state (store-to-load interlocks +9%). Calling the context's `count`
  instead, relative repeat tests or `ctx.base` for the local base recovered
  at most half.

- Cold one-shot calls on empty input execute about 70 more instructions
  than the main branch's (2,635 against 2,563, 2026-10-30), and are 3.7%
  slower. The 44-byte text at levels -5 to 10 runs 2-6% slower. There are two
  causes:
  - The frame setup (`begin_sized`, `compress_once_into`) is no longer
    inlined into `Compressor::compress_to_slice_with`. Forcing the inlining
    added instructions.
  - The store carries the full-block destinations' state.

- The `fast` kernel's speed depends on where it lands in the binary. On
  2026-10-29 a change elsewhere left its instructions identical (5,035M
  for 800 Alice level 1 calls). But the change raised branch mispredictions
  from 9.28M to 9.99M and the kernel's time by 1.8% (Ryzen 9 7950X). Measure
  kernel changes by instruction and misprediction counts as well as time.

- SIMD: the lazy finders compare row tags with one vector compare.
  Fast/dfast and lazy search share the 128-byte match-length scan. The
  optimal parser and LDM use native-vector kernels (`opt_count`).

  The entropy coders run in the backend's feature context without explicit
  vector code. The pre-splitter's 32-bit distance and histogram merges also
  run in that context. Histogram counting is scalar. Output is identical on
  every backend.
- See the [benchmarks](../docs/benchmarks/encoder-comparison.md) for the
  current end-to-end ratios. Text at the fast levels and the lazy levels
  6–12 still trails the reference. After the small-table widths (2026-10-18)
  the fast kernel executes 1.34x the reference's instructions on Alice at
  level 1, against 1.48x before. That is 11.99M against 8.96M over three
  calls.

  Per match it executes about 146 instructions plus 27 to restart the search,
  against the reference's 87 plus 28. It executes 21 conditional branches
  against 10:
  - bounds tests in the backward extension, the first-word count and the
    post-match fill
  - the `Vec` capacity tests of the literal and sequence pushes.

  Per two probed positions it executes about 61 instructions against 54.
  Mispredictions are at the reference's level.

  Removing instructions did not make the kernel faster (i7-13700KF, paired
  cold calls). These changes were tried:
  - A literal buffer whose length runs ahead of the stored literals. It
    executed up to 3.5% fewer kernel instructions, but was 1-4% slower on
    text at levels -5 and -1.
  - The repcode read clamped instead of bounds checked: 7% fewer kernel
    branches, 1-2% slower.
  - The long count out of line: 1.5% faster at level 1, 2% slower at -5.
  - A branch-free eight-byte backward extension. It had a quarter fewer
    mispredictions in callgrind's model and was 7% faster on 1 MiB of text at
    -5. But it was 5-6% slower on Alice at -1 and 1-5% on binary data.
  - The clamp limit unified with the probe window's: 1.6% more instructions.
  - The post-match fill bounded by one 10-byte window and repcodes held as
    `usize`: no gain.

  random-1m timings move by 5-15% between builds from code placement alone.
- Cold, the row finder plus its table setup runs at the reference's speed on
  1 MiB of text (levels 9-12, i7-13700KF). This was measured against
  `ZSTD_generateSequences` with the entropy stage short-circuited. The
  pre-splitter was the larger part of the rest (1.3M extra instructions on
  1 MiB at level 9) before it was compiled per rate. The entropy stage after
  `build_seq_store` executes at or below the reference's instruction count
  (2.43M against 2.50M there).

  On Alice at levels 7-8 (minimum match 4, 16-slot rows) the finder is still
  2-3% slower and executes about 4% more instructions. Two per collected
  candidate are for the masked buffer index. The finder is bound by memory
  latency (without its prefetches it is 15-26% slower), so instruction counts
  are a poor proxy there.

  The row view now moves per reset (see
  [Engine lifecycle](#engine-lifecycle)). Before that, the finder measured
  2-6% slower in a reused context on an input identical to the previous one.
  The view recovers 0.2-6.5% at levels 4-10. The reference's salt measured
  1-3% more at levels 6-8 with ROW 16 (2026-10-29).

  btlazy2 executes about 21% more instructions than the reference on Alice at
  level 12, at equal or better speed. The extra instructions are index
  arithmetic and bounds checks in the tree walk. These changes were measured
  and rejected (2026-10-18):
  - the row search out of line (0.5-4.5% slower)
  - the reference's branch-free next-slot arithmetic instead of the lookup
    table (0-1% slower)
  - the row update out of line (1.5-2.5% slower)
  - row state pre-cut into rows and generic over the row size (no gain).
- A cold one-shot call into a `Vec` zeroes its destination before writing it
  (`compressBound` of one block, and one block's bound ahead for longer
  inputs). This costs about 0.8 µs per 64 KiB on the i7-13700KF. The
  reference writes into uninitialized memory and does not pay this cost.
  Sizing the destination down would change the capacity the entropy coder's
  fit decisions see. Writing without zeroing needs `unsafe` or bit writers
  that append.
- The select's stand-in picked by the word's low bit was measured against one
  fixed stand-in followed by the validity test (2026-10-15, first 20 MB of
  `silesia.tar`). `ZSTD_match4Found_cmov` uses the fixed form. The fixed
  stand-in was 1% slower at level 1 and 3% slower at level 3.

  The clamp in fast's loop, the prefetches and dfast's inlined count were
  measured on an Apple M5 Pro (2026-10-17). There were three or more
  interleaved runs of both builds, with one reused context per input. The
  inputs were:
  - 1 KiB to 128 KiB slices of Alice, the structured binary corpus and zstd's
    `large-literal-and-match-lengths` file
  - 1 MiB of the synthetic text and binary corpora.

  Against the previous loops, the times changed as follows:
  - level -5: 2-18% less
  - level 1: 0.3-15% less
  - level 2: 0.3-14% less
  - level 3: 1-11% less (1 MiB of text unchanged)
  - level 4: -3% to +1%.

  The largest gains are on small inputs. One case measured slower, 1 MiB of
  binary data at level 2 (+5%). It is equally slower with dfast's loop left
  untouched, so the slowdown comes from code placement elsewhere, not from
  this loop.
- The same changes were rechecked on the i7-13700KF (2026-10-17). The
  recheck used the comparison harness's profile driver, with seven to nine
  interleaved process pairs per case on one pinned core.

  The clamp as first written (`(bytes == word) & (offset == clamped)`)
  compiled to a second, mispredicted branch. Text at levels -5 to 2 took
  5-17% longer than with the select (callgrind: 40% more mispredicted
  conditional branches with 4% fewer instructions). With the folded test, the
  clamp is back to the select's time on text. It is 1-5% faster on 64 KiB of
  binary and random data at levels -5 to 1. A `select_unpredictable` between
  the loaded word and the probe's complement was as slow on text as the split
  test.

  dfast's inlined count took 3-6% longer on text at levels 2 to 4 (Alice at
  level 2, 1 MiB at levels 3 and 4). It saved 2-3% only on 44 bytes. dfast's
  prefix loop therefore went back to the out-of-line count. Removing the
  prefetches did not remove the slowdown on text, and they were kept.
- More changes were measured and rejected on the M5 (2026-10-17, interleaved
  runs of both builds). These loops' timings move by up to 10% between builds
  that differ only in code elsewhere, through inlining, register allocation
  and placement.
  - dfast's candidates clamped as fast's are. Clamping both was up to 18%
    faster on single blocks up to 16 KiB at level 3. But on 1 MiB of binary
    data it was 6% slower at level 3 and 16% at level 4. On 128 KiB it was
    4-6% slower at level 4. The cause was that the compiler turned the long
    candidate's clamp test into a branch that waited on the table load.

    Choosing per block (clamped only on a frame's first block, or while the
    history is under `4 << hashLog`) fixed 1 MiB. But as a second instance of
    the loop the choice moved `compress_block_mls` out of line, and as a
    run-time flag it cost a register. Either form made a single 128 KiB block
    3-12% slower. Clamping only the short candidate gave 1-4% on small inputs
    and lost 3-5% on 128 KiB blocks.
  - dfast's validity tests as branches: 5-18% faster up to 16 KiB, 11-32%
    slower on 128 KiB blocks.
  - dfast's repcode read clamped instead of bounds checked: no change.
  - dfast's searched index taken where the search stops or read back from the
    short slot just written: no gain, 8-11% slower on 128 KiB.
  - The per-position `ip + 256` prefetch on aarch64: 1-4% slower.
  - NEON kernels for the 32- and 64-slot tag masks (`vuzp` in place of
    `vld2q`/`vld4q`): up to 6% slower at level 10, no change at 12.
  - NEON kernels for match counting in 64-byte blocks (`vshrn` nibble masks).
    There was no change at levels 1 and 3. They were 0.5-1% slower at 16 and
    19, and up to 7% slower on highly repetitive input.
- dfast's kernel is latency bound. On Alice at level 2 it takes about 78% of
  a cold call's time but 67% of its instructions. It executes 18.3M
  instructions over three calls against the reference's 12.3M, while matching
  or beating its time:
  - About 61 instructions against 51 per searched position: the repcode test
    with its bounds check, the word-dependent stand-in select and about 16
    spills and reloads. The spills occur because the loop's values do not fit
    x86-64's 15 registers.
  - About 185 against 121 per match: store bookkeeping, `SeqDef` packing and
    bounds-checked insertions.

  Removing instructions (the wild literal copy alone, a branch-free catch-up,
  one match tail shared by all exits) did not change the time. Only taking
  work off the post-match load chain did. Prefetching the four likeliest
  match ends instead of the match end's own candidates was 1-3% slower. The
  44-byte input at level 3 (run-time widths) is 1.5-3% slower than before the
  look-ahead (a 0.5 µs call).

  These changes were measured and rejected (2026-10-18, i7-13700KF, paired
  runs):
  - `branches::unlikely` on the candidate exits: 18% more instructions,
    because LLVM lost the constant widths.
  - An un-pipelined loop: same instructions, 1-3% slower.
  - A branch-free backward extension: 28% fewer mispredictions in callgrind's
    model, 1-2% slower. The hardware predicts the catch-up branch far better
    than the model.
  - Software pipelining one position ahead: 21% more instructions, 4-8%
    slower.
  - A lean loop with match handling after it: 2% faster on text, up to 3.8%
    slower on random data.
  - The post-match insertions and repcode check through one 10-byte window:
    2.3-3% fewer instructions, 1-2% slower.
  - `&` instead of `&&` in the repcode test: 3% more instructions.
- These results are for the Silesia corpus (`silesia.tar`, 2026-10-15, warm
  contexts and the fastest of several runs, as lzbench measures):
  - fast compresses about 5-10% faster than before the constant widths and
    the validity branches, at 0.91-0.93x the reference's speed.
  - dfast and greedy/lazy/lazy2 still run 6-14% slower than the reference.
  - btlazy2 and the optimal parser are at or above the reference's speed.

  Fast's prefix loop executes about 58 instructions per two probed positions
  against the reference's 45. The causes are bounds checks on the repcode
  read and the probe windows, and reloads of spilled values.
- These changes were measured and rejected (2026-10-15, first 20 MB of
  `silesia.tar`):
  - Carrying fast's `current0` out of the loop instead of through it: 0.5-1%
    slower.
  - Reading the repcode word at `ip2.saturating_sub(rep)` to drop its bounds
    check: 2-3% slower with the select, noise with the branches.
  - The search loop out of line in its own function: 5-10% slower. The call
    and the result per match cost more than the registers it freed.
  - dfast's candidates with branches: level 3 +1%, level 4 6% slower.

  dfast's compiled-in table widths measured no change then, because LLVM
  merged the inlined instances into one loop with run-time widths. As
  separate functions they are now kept.

  A sequence store written through a block-long cursor kept its positions in
  registers and gave dfast 5%. But its buffers had to be initialized at full
  capacity to be written safely. A cold one-shot call on 64 KiB then paid
  about 2.5 us more (32-50% at levels -5 to 1). That trial therefore kept the
  store on `Vec`. The current dense full-block promotion above avoids paying
  that setup for short inputs.

  The constant widths for every match length at once instead of per default
  pair cost 100 KB of code for the same instruction count. Timings of one
  build against another varied by about 3% with the register allocation
  alone, so these comparisons interleave several runs of both builds.
- The row finder issues the reference's row prefetches (`ZSTD_row_prefetch`
  from `ZSTD_row_fillHashCache` and `ZSTD_row_nextCachedHash`, 8 positions
  ahead) and its per-candidate prefetch through the `branches` crate's safe
  `prefetch_read_data`. The hash chain and binary tree have no prefetch
  points outside dictionary modes, so none are ported.
- A cold one-shot call's heap footprint sits close to glibc's dynamic trim
  threshold on 1 MiB inputs. Growing per-call allocations by a few hundred
  KiB makes every call return and re-fault the heap top (see
  `fill_codes`).
- The reference also resets indices when it reallocates its workspace for
  larger parameters. mzstd resets them only on first use or near
  `ZSTD_CURRENT_MAX`. Frames are unaffected. A reused reference context
  writes the same bytes as a fresh one (`zstd-ffi/tests/reuse_probe.rs`), and
  so does a reused mzstd engine. But internal index values differ from a
  reused reference context's.
- Allocation sizes do not follow the reference's workspace accounting.
- Platform constants are the reference's 64-bit ones (`ZSTD_CURRENT_MAX`,
  `ZSTD_WINDOWLOG_MAX`). On 32-bit targets mzstd still writes what a 64-bit
  build of the reference writes. A 32-bit build of the reference caps the
  window at 2^30 and corrects overflow earlier. The frames of mzstd and that
  build can therefore differ for very large windows or inputs.

### Alice follow-up (2026-10-29)

The dense full-block writer, relative lazy prefix positions and packed
code/width maps above were chosen with paired Alice runs on AMD. These
alternatives were rejected: eager cursor initialization, promotion in
dfast/lazy and a separate padded-input specialization. Current timings
against C and the main branch are in the
[benchmark results](../docs/benchmarks/README.md).
