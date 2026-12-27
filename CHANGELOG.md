# Changelog

## Unreleased

- **`Decompressor::reserve` allocates a decoder's buffers ahead.** A new
  decoder allocates its tables and buffers during its first frames: 14
  allocations in a first pass over small frames. The new call,
  `reserve(max_block_size, max_window_size)`, makes them when the caller
  chooses, for example when a program starts its worker threads. Frames within
  the two sizes then decode without an allocation, the first one included;
  larger frames grow the buffers as before. The call moves the work and does
  not remove it. A decoder on which it is not called does what it did.
  `benches/decompress.rs` gains the `decompress-first-frame` group.

## [v0.2.20](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.20) - 2026-12-26

- **Security: long distance matching with the `fast` strategy lost data
  (GHSA-5p53-vq4f-66pr).** Versions 0.2.14 to 0.2.19 could write a corrupt
  frame when `LongDistanceMatching::Enabled` was used with the `Fast`
  strategy: negative levels, levels 1 and 2, or an explicit `Strategy::Fast`.
  Long distance matching runs the finder several times per block, and a later
  run replaced the sequences that an earlier one had stored in the full-block
  destinations. Such a frame decoded to fewer bytes, or failed with an invalid
  offset. A frame without a content size and a checksum, which is what
  `Compressor::writer` writes by default, could decode short with no error.
  These blocks now stay in the sequence store's vectors
  (`SeqStore::keep_in_vectors`), and the frames are byte-identical to zstd
  1.6.0 again. Automatic long distance matching is not affected, because it
  starts only with the optimal parser. **Data that was compressed with an
  affected version and configuration must be compressed again from its
  source**: the missing bytes are not in the frame. Reported by @maschwenk.
- **Dependencies updated.** The workspace and fuzz lockfiles move to the
  latest compatible releases. `branches` (0.5.1 to 0.5.2) is the only direct
  dependency of the library that changes. The AFL package moves from `afl`
  0.18 to 0.19, and CI installs `cargo-afl` 0.19.2 to match it. `ureq` 3.6
  uses `aws-lc-rs` for TLS where 3.5 used `ring`, so the `hotpath-cloud`
  profiling feature now needs a C compiler for `aws-lc-sys`.
- **Lockfiles no longer pin yanked crates.** `serde`, `serde_core` and
  `serde_derive` move from 1.0.229 to 1.0.230 and `pin-project-lite` from
  0.2.17 to 0.2.19 in the workspace and `benchmarks/comparison`. Only
  benchmarks and profiling use them.
- **Documentation in simpler English.** The README, guides, architecture
  specifications and benchmark pages use shorter sentences with one meaning
  each (ASD-STE100 style). The technical content is unchanged. The first
  "Engine lifecycle" diagram in `architecture/encoder-core.md` had a malformed
  closing fence, which also swallowed the next text and diagram. It is now
  correct.

## [v0.2.19](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.19) - 2026-12-21

- **Streaming decodes a block from the caller's input.** A session used
  to copy every block's content into its scratch buffer first; it now
  does so only for a block that arrives in pieces, and decodes one that
  is all in the call's input where it lies. Results are unchanged.
  Streaming 64 KiB at a time takes 0.5-1.2% less time (4 MiB of mixed
  data: 2729 us where it took 2762; zstd 1.6.0: 2767; i9-13900K).
- **Small frames decode faster.** A block's Huffman tree description is
  now read by code compiled for the selected SIMD level
  (`HuffmanTable::read_on`: BMI2 bit reads, 32-byte row stores), the
  weight decoder refills in line near the start of its stream, where most
  of a short stream's refills are, and its last loop keeps both FSE states
  in registers. Output and errors are unchanged. A thousand 120-byte
  records, one frame each, decode in 1207 us where they took 1300 (zstd
  1.6.0: 1190; i9-13900K, AVX2).
- **Small frames with a dictionary decode faster.** A match that lies
  inside the dictionary, 32 bytes or more before its end, is now copied in
  chunks like literals (`Executor::copy_from_dictionary`); it used to take
  the cold exact path with two `memcpy` calls, and such frames hold little
  else. Output and errors are unchanged. A thousand 120-byte records with
  a trained dictionary decode in 200 us where they took 229 (zstd 1.6.0:
  161; i9-13900K, AVX2). The last sequences of a frame decoded into a
  slice, which lack the room for chunked copies because the frame's
  output ends there, are copied in line as well
  (`Executor::copy_at_the_end`, `copy::copy_short`) when their match does
  not overlap what it writes: 188 us for the same records.
- **Decoding sequences is faster.** A block of 16 sequences or more is
  now decoded and executed in a loop of its own
  (`Executor::run_stretch`): a separate function that works on copies of
  the decoder's state, carries table rows in place of states, and holds
  no call, not even for the refills near the start of the bitstream
  (`BitContainer::reload_in_line`). The old loop stored its bit container
  and FSE states for every sequence, because they shared a struct with
  the repeat offsets, which are indexed by a value from the stream; it
  remains for small blocks, with the same refills. Output and errors are
  unchanged. Decoding takes 10% less time on column buffers, 8-10% less
  on text, 7% less on a 1 MiB binary and 6% less on small frames with a
  dictionary (i9-13900K, AVX2); on the columns it now takes 1% longer
  than zstd 1.6.0 does, where it took 13% longer.
- **Decoding is faster where matches are short and close**, as in columns
  of integers and other fixed-width records. A match with an offset below
  16 used to start with a 16-byte load of bytes the sequence before it had
  just stored, which waits for those stores. Its first 16 bytes are now
  copied in the reference's 8-byte steps (`ZSTD_overlapCopy8`), and only a
  longer match goes on with the rotating period vector. Output is
  unchanged. Decoding takes 2-7% fewer cycles on column buffers and
  2-5% fewer on text and CSV (Threadripper PRO 3975WX, AVX2).
  `benches/decompress.rs` gains the `decompress-frames/columns` group.
- **Level 3 compresses long streams faster.** A stream longer than its
  window is searched mostly by `dfast`'s extDict variant, which now picks
  the segment that holds a table entry with a select instead of a branch,
  as `fast`'s variant does (`locate`, `segment_matches`,
  `segment_matches64`), compares a prefix match's first two words inline
  and keeps its loop's values out of memory. Output is unchanged.
  Streamed 64 KiB at a time, first 6 MB of Silesia's files: mozilla
  16.1 ms where it took 17.2 (zstd 1.6.0: 13.7), osdb 21.5 from 22.6
  (19.6), samba 16.1 from 16.8 (15.4), dickens 29.8 from 30.2 (28.6).
  i9-13900K, AVX2.
- **Level 3 compresses short and streamed inputs faster.** The `dfast`
  search tested its candidates with branches whenever the window spanned
  sixteen long tables, which holds from the first byte of any stream of
  unknown size and of any input above 1 MiB. A block now takes branches
  only once eight tables of history (1 MiB at level 3) precede it, and
  selects until then (`double_fast::takes_branches`). Output is unchanged.
  Level 3 on the first 1.5 MB of Silesia's files: mozilla 2.91 ms where it
  took 3.72 (zstd 1.6.0: 2.49), osdb 4.23 from 5.05 (3.99), samba 3.77
  from 4.43 (3.71), dickens 6.50 from 6.78 (6.56); all 212 MB 652 ms from
  657 (636). Streamed 64 KiB at a time: mozilla 2.42 ms from 3.26 (2.08),
  Alice 630 us from 717 (636). Generated text (`corpus::text`, 1 MiB,
  streamed) is 4% slower, 2.21 ms from 2.12. i9-13900K, AVX2.
- **Level 3 and 4 are faster where one context writes many small frames.**
  After a match, the `dfast` search hints the processor at the next
  position's two candidates. A reused context keeps its tables, so a
  candidate may be an index an earlier frame left behind, and the hint
  then went to an address about 4 GiB past the input, which costs a walk
  of the page tables each time. Hints now go to candidates inside the
  input only, and not at all while the history is at most 128 KiB. Matches
  of 9 to 16 bytes are also counted inline. Frames are unchanged. With one
  frame per column buffer (Arrow IPC, a spill file), as on the buffers of
  DataFusion's spill benchmark, level 3 takes 5-9% less time
  (i9-13900K, AVX2); whole text and CSV files take 0.5-1.2% more, for the
  test before a hint. `benches/compress.rs` gains the `frames/columns`
  group and `zstd_ffi::corpus::columns`.

## [v0.2.18](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.18) - 2026-12-17

- Update the optional `hotpath` profiling dependency to 0.34.0.
- **Huffman weight tables the reference cannot hold are rejected.** A
  compressed literals block whose FSE-coded Huffman weights use a 6-bit
  table describing symbol 12 or above now fails with
  `InvalidDataKind::HuffmanTable`, as zstd's `HUF_readStats` workspace
  check rejects it; it used to decode. Found by ClusterFuzzLite
  (`decompress`).
- **ClusterFuzzLite image build retries `apt-get`.** A transient Ubuntu
  mirror sync no longer fails the fuzzing and coverage jobs.
- **Workspace-wide package metadata.** `version`, `edition`,
  `rust-version`, `license`, `repository` and `homepage` live in the root
  `[workspace.package]`, and `mzstd`, `mzstd-ffi` and `zstd-ffi` inherit
  them; shared dependencies (`mzstd`, `zstd-ffi`, `thiserror`,
  `fearless_simd`, `hotpath`, `criterion`, `cc`) come from
  `[workspace.dependencies]`. `zstd-ffi` now carries the workspace version
  and MSRV and keeps the vendored library's license and homepage.
- **The release workflow publishes the workspace.** `cargo publish
  --workspace` releases `mzstd` and `mzstd-ffi` together from one tag, after
  checking the tag against every publishable member's version.

## [v0.2.17](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.17) - 2026-11-26

- **`DecodeLimits::with_unbounded_window`** and
  `DecodeLimits::UNBOUNDED_WINDOW_SIZE` accept every window a frame header
  can declare, up to 3.75 GiB (exponent 31 with any mantissa), as the
  reference's one-shot decoders do, which ignore `ZSTD_d_windowLogMax`.
  `with_max_window_log(31)` still stops at 2 GiB, the reference's streaming
  limit. `mzstd-ffi`'s `mzstd_decompress` now uses the unbounded limit, as
  `ZSTD_decompress` does: frames declaring a window above 2 GiB decode
  instead of failing.
- **Dictionary decoding matches zstd 1.6.0's history.** A Zstandard-format
  dictionary's magic number, ID, entropy tables and repeat offsets are no
  longer history: a match reaching past the first content byte is now
  `InvalidDataKind::Offset`, as 1.6.0's `ZSTD_DDict` rejects it (#4991),
  for `DecodeDictionary` and `PreparedDictionary` alike, and
  `DecodeDictionary::content_len` counts the content alone. 0.2.16 kept
  1.5.7's behavior, which the `decode_dictionary` ClusterFuzzLite target
  caught; frames that encoders write never reference the header, so their
  decoding is unchanged.

## [v0.2.16](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.16) - 2026-11-24

- **Reference updated to zstd 1.6.0.** The vendored submodule and the
  `zstd-ffi` oracle move from 1.5.7 to 1.6.0, and single-threaded encoding
  is byte-identical to 1.6.0's `ZSTD_compress2` and `ZSTD_compressStream2`.
  Frames change where 1.6.0's do:
  - **Long distance matching.** The gear hash keeps what a reset feeds it
    (1.5.7 discarded it), which moves LDM's split points: every frame
    compressed with LDM differs from 0.2.15's. A hash log derived for a
    window no larger than the hash rate is now the minimum, 6, instead of
    the maximum.
  - **Dictionaries at btopt and above.** A Zstandard-format dictionary's
    literal and match length tables are built over the whole alphabet, and
    a symbol costing at least the price scale seeds a frequency of 1
    (`ZSTD_freqFromBitCost`), so the first block's prices change for
    dictionaries whose tables leave out codes or whose Huffman codes reach
    12 bits.
  - **Block splitting** stops at 196 splits after the first half of a
    range too, for blocks of many short matches.
  - A prepared fast or dfast dictionary larger than 2^24 - 2 bytes whose
    repeat offsets reach past the suffix it keeps is now
    `DictionaryError::Corrupted`, as 1.6.0 refuses to create the CDict.

  LDM includes level 22 on inputs over 64 MiB or of unknown size, where
  its 2^27 window turns LDM on by default. The decoder needed no change:
  1.6.0's streaming decoder now drops a dictionary once the frame's output
  reaches the window, the rule mzstd already applied.

  The oracle's `targetCBlockSize` overrun into short destinations is fixed
  in 1.6.0 (#4981): `oracle_capacity_overrun` and
  `capacities_the_reference_overran_fail_with_output_too_small` now require
  that no capacity overruns and that mzstd agrees with the reference at
  every one. The `parameter_parsing` fuzz target compares LDM hash rates
  above the window again, which 1.5.7 sized as 2^30-entry tables.

  lzbench on `silesia.tar` (i7-13700KF, one pinned core, `-t8,8`, fastest
  of two to five interleaved rounds; `docs/benchmarks/lzbench-2026-11-24.md`):
  mzstd's sizes equal zstd's at every level before and after, and level 22
  changes from 52,284,290 to 52,284,094 bytes with 1.6.0's LDM. mzstd after
  over mzstd before has median speed ratios of 0.998 for compression and
  0.994 for decompression over levels -5 to 22, within the 2-5% median
  spread between rounds of one binary; the unchanged decoder moved by up to
  10% between the two binaries. zstd 1.6.0 decompresses about 2% faster
  than 1.5.7 here, so mzstd's median ratio to the reference fell from 0.961
  to 0.928: 1.6.0's sequence decoder now reads the FSE next-state fields at
  the state update, as mzstd's already does (see
  `architecture/decoder-performance.md#sequences`), and there is nothing to
  port.
- Update the optional `hotpath` profiling dependency to 0.33.0.

## [v0.2.15](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.15) - 2026-11-19

- **The reference Huffman port no longer overflows on eight pair-decoded
  literals.** When the exact decoder rejected a one-stream section of exactly
  eight literals decoded with pair rows (a dictionary's table reused by a
  treeless block), `HUF_decodeStreamX2`'s port computed `end - 9` before
  comparing it, which panics in builds with overflow checks; it now tests
  `p + 9 < end`, as the reference's pointer comparison does. The general
  four-stream path likewise no longer computes `oend - 7` for six or seven
  literals. The ClusterFuzzLite
  input is kept as
  `fuzz/afl/regressions/decode_dictionary/cfl-pair-stream-eight-literals.bin`.
- **The zstd oracle stays a release build under fuzzing toolchains.**
  ClusterFuzzLite's `CFLAGS` define `FUZZING_BUILD_MODE_UNSAFE_FOR_PRODUCTION`,
  which makes zstd 1.5.7 drop its raw-block fallbacks in `ZSTD_c_targetCBlockSize`
  frames, run overflow correction on every block and skip the decoder's
  dictionary ID check; `differential_c` then failed on a frame mzstd encodes
  exactly like release zstd. `zstd-ffi`'s build script now force-includes
  `shim/production.h`, which undefines the macro in every unit, and the shim
  refuses to compile if it is still defined. The input is kept as
  `fuzz/afl/regressions/differential_c/superblock-fuzzing-build-mode.bin`.
- **`parameter_parsing` no longer allocates an 8 GiB LDM table.** An LDM hash
  rate log above the window log with no LDM hash log wraps zstd's derived
  hash log to 30 in both implementations; `reference_parameters` now skips
  comparing such lists. The ClusterFuzzLite input is kept as
  `fuzz/afl/regressions/parameter_parsing/ldm-hash-rate-above-window.bin`.

## [v0.2.14](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.14) - 2026-11-12

- **Faster large inputs in lzbench: sequence encoding, the `fast` finder,
  decoding into uninitialized output and Huffman literals.** Profiled on
  `silesia.tar` through `mzstd_compress` and `mzstd_decompress` as lzbench
  builds them (`-C target-cpu=native`, Ryzen 9 7950X VDS); frames are
  unchanged and byte-identical to zstd 1.5.7.
  lzbench master `a6fa8aa` on `silesia.tar`, `-t8,8`, one pinned vCPU of
  a shared host (2026-11-12), speed relative to zstd 1.5.7 in the same
  run, fastest of three rounds, with 0.2.13 in the same rounds in
  parentheses. Compression: 0.996 (0.957), 1.002 (0.958) and 0.993 (0.956)
  at `--fast` 5, 3 and 1; 0.979 (0.963), 0.989 (0.952) and 1.011 (0.989)
  at levels 1, 2 and 3; 0.976 (1.031) and 0.990 (0.962) at levels 5 and
  8; 1.049 (1.030), 1.069 (0.984), 1.247 (1.167) and 1.124 (1.082) at
  levels 11, 15, 18 and 22. From level 5 up single rounds differ by up to
  33 points and only the sequence encoder changed, so those differences
  are within noise. Decompression: 1.006 (0.929), 0.998 (0.924) and 0.987
  (0.931) at `--fast` 5, 3 and 1; 0.956 (0.939), 0.947 (0.935) and 0.956
  (0.940) at levels 1 to 3; 0.965 (0.959) and 0.950 (0.946) at levels 5
  and 8; 0.959 (0.954), 0.957 (0.958), 0.966 (0.939) and 0.936 (0.895) at
  levels 11 to 22. Compression at `--fast` 5 and 1 and at levels 1, 2, 5
  and 8 remains behind zstd by up to 2.4%, and decompression from level 1
  up by 3.4-6.4%. Raw output of every round in
  `docs/benchmarks/lzbench-2026-11-12.md`.
  - *Sequence encoder.* `entropy::sequences::encode` now works in batches
    of 64 sequences and two loops. An out-of-line `prepare` gathers each
    sequence's extra bits and the transforms its three codes select into a
    stack record; the state loop then advances the three FSE states with
    the new `CState::advance`, joins their bits with the extra bits and
    packs them straight into the destination's next 520 bytes
    (`BitWriter::room` and `advance`; a stack buffer and
    `BitWriter::append` within 520 bytes of its end). The states and the
    bit container stay in registers; before,
    each state went through the stack on its chain of dependent table
    loads. 98 instructions and 22 cycles per sequence became 80 and 18
    (level 1: 227M to 179M cycles per call; the reference's
    `ZSTD_encodeSequences` takes 256M). `SeqCodes::extra` reads masks from
    one byte-indexed table (`seq_store::EXTRA`) instead of building them
    from bit counts.
  - *`fast` (levels -7 to 2).* Once a store holds the full-block
    destinations, every block that fits them runs on the `SeqCursor`,
    including the 64 KiB halves the pre-splitter cuts; only full 128 KiB
    blocks did, and about a quarter of the finder's instructions ran in
    the vector writer (level -5: 3840M to 3731M instructions per call).
    The search loop reads a position's candidate and writes the
    position's index into the hash slot in one step, for `ip0` and `ip1`
    together and after its exit test, which leaves the table as the
    reference does and the loop two candidates to carry instead of a
    candidate, a slot and a hash (level 1: 2.3% fewer instructions).
    `mem::count_behind_simd` compares a second word inline before the
    out-of-line scan, as two scalar words: the match's length decides
    where the next search starts, and a sixteen-byte compare in a vector
    register delayed it (level 1 616 to 637 MB/s, level -5 869 to 900,
    eight interleaved rounds).
  - *Decoder.* The fixed-output sequence loop prefetches for writing one
    line 128 KiB past each sequence's end (`ahead::prefetch_write`), while
    a whole room follows the block's in the output
    (`WriteAhead::covers`, `Executor<GROW, AHEAD>`), so the zeroing of the
    next block's room finds its lines cached. Blocks with raw literals
    had no loop that prefetched for them: at `--fast=5` the zeroing took
    an eighth of the decode. Through `mzstd_decompress`, level -5 went
    from 0.918 to 1.001 of zstd's speed, level 1 from 0.935 to 0.959 and
    level 8 from 0.959 to 0.983 (best of twelve decodes, three interleaved
    rounds).
  - *Huffman literals.* In AVX-512 feature contexts (lzbench's
    `-C target-cpu=native` on Zen 4 and Ice Lake or later) the four
    streams are now decoded in lockstep, one lookup of every stream per
    step, as the reference's assembly loops do: `pair_rounds_lockstep`
    replaces the three-and-one `pair_rounds_serial`, and the new
    `single_rounds_lockstep` serves single-symbol sections on every
    backend. The compiler vectorized such loops into gathers, which is
    why they were avoided; the rows are now read with atomic loads
    (`PairTable`, and `LockstepRows`, an 8 KiB copy of the single rows
    built on a table's first lockstep decode or by `build_shared`), which
    are ordinary loads that cannot become a gather, each refill ends a
    basic block (`Sentinel::reload_parked`), and the stream positions
    stay in memory (`bits::Parked`) so that the bit containers keep the
    registers. Through `mzstd_decompress`, relative to zstd: x-ray
    (1 MiB, level 1) 0.770 to 0.829, dickens (2 MiB) 0.930 to 0.948,
    samba (1 MiB) 0.974 to 0.994. A table shared before its copy was
    built decodes single-symbol sections as before.
  - Measured and not kept: the sequence encoder as one loop, a rotating
    three-stream order for the AVX-512 Huffman pair loop, two alternating
    code histograms in `fill_codes`, a second prefetched line per
    sequence, dropping the literal loops' prefetch, and in `fast` the
    forward count ahead of the backward extension, an early prefetch of
    the next search's candidate and the preceding byte carried in the
    probe window, and in the lockstep Huffman loops clamped refills,
    parked output positions and narrow loads of a pair row's fields; see
    the known gaps of `architecture/encoder-core.md` and
    `architecture/decoder-performance.md`.
  - *Small inputs are not faster, and tiny frames decode slightly
    slower.* The cold comparison (inputs up to 1 MiB) is unchanged within
    its noise: compression at a median 1.216x zstd's speed and
    decompression at 1.521x, against 1.248x and 1.517x on 2026-11-09. A
    cold `Decompressor::decompress` of an empty or 44-byte frame executes
    31 more instructions, about 4% of the call (726 against 695 and 901
    against 870): LLVM no longer inlines `decode_into` and `trim` into
    it. `#[inline]` on both recovers 13 of the 31 and is not applied.
- **Benchmarks rerun for 0.2.14 (2026-11-12).** The cold
  comparison against zstd 1.5.7 is recorded again as `long-20261112`
  (`docs/benchmarks/encoder-comparison.*`, `decoder-comparison.*`, the
  per-level pages and charts, size manifests and Criterion samples under
  `docs/benchmarks/{encoder,decoder}-comparison-2026-11-12/`), and lzbench
  ran again on 0.2.14 and on 0.2.13
  (`docs/benchmarks/lzbench-2026-11-12.md`). The README, the level ladder
  of `docs/introduction.md`, `docs/benchmarks/README.md`,
  `docs/benchmarking.md` and the known gaps in `architecture/` carry the
  new figures. The 2026-11-09 records (`encoder-comparison-2026-11-09/`,
  `decoder-comparison-2026-11-09/` and `lzbench-2026-11-09.md` under
  `docs/benchmarks/`) are removed; their medians remain as the reference
  column of the two comparison reports.
- Reorganize the documentation website and the README for readers, matching
  the mbrotli book. The sidebar has five parts in reading order (Start here,
  Guides, Performance and correctness, How it works, Contributing) and folds
  nested chapters: the 48 per-level benchmark pages and the architecture
  specifications open under their parent. `architecture/README.md` groups its
  specifications into sections with reading paths and one-line scopes, and
  each section gets a generated landing page. The catch-all user guide is
  split into `docs/configuration.md`, `docs/memory.md`,
  `docs/decompression.md` and `docs/streaming.md`; `docs/README.md` becomes
  the API chooser, and output compatibility moves into `docs/correctness.md`.
  The landing page leads with a round trip and a level ladder drawn from the
  2026-11-09 lzbench run. The theme has its own light and dark palette and a
  dialog that shows a Mermaid diagram at its natural size. The README leads
  with a quick start and one API table and links into the site; its
  explicit-parameters example moves to the configuration guide. The book
  build now also checks every README link into the published site.
  Documentation only; the crate is unchanged.

## [v0.2.13](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.13) - 2026-11-11

- Publish the user guides, runnable recipes, architecture specifications, and
  benchmark data as an mdBook on GitHub Pages, matching the mbrotli book’s
  layout and topics. Add documentation CI with example execution, Mermaid
  diagrams, search, and local-link/anchor validation.

## [v0.2.12](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.12) - 2026-11-09

- **Fuzzing: the `output_capacity` oracle no longer corrupts the heap.**
  With `ZSTD_c_targetCBlockSize`, zstd 1.5.7's sub-block writer
  (`ZSTD_compressSubBlock_literal`, `ZSTD_compressSubBlock_sequences`)
  copies table descriptions without checking the room left, so
  `ZSTD_compress2` into a destination somewhat smaller than the frame
  wrote past the buffer of `zstd_ffi::oracle::compress2_capacity`; the CI
  fuzz campaign for v0.2.12 aborted on the corruption. The oracle now puts
  a guard band after the capacity it passes and returns the new
  `oracle::CAPACITY_OVERRUN` error when the reference writes into it or
  reports more than the capacity. mzstd itself was not affected: it
  returns `OutputTooSmall` at every such capacity, which
  `tests/compressor_target_block.rs` now checks capacity by capacity.
  New `zstd-ffi/tests/oracle_capacity_overrun.rs`, and two inputs in
  `fuzz/afl/regressions/output_capacity/`.
- **`ZSTD_c_targetCBlockSize` is implemented.** A target compressed block
  size cuts each block into sub-blocks of about that many compressed bytes,
  so a receiver can start decoding before a whole 128 KiB block has
  arrived; the frame is byte-identical to `ZSTD_compress2` and
  `ZSTD_compressStream2` with the same parameter. It is a port of
  `ZSTD_compressBlock_targetCBlockSize` and `ZSTD_compressSuperBlock`
  (`zstd_compress_superblock.c`): the whole block's tables and their
  descriptions are built once, sub-blocks are sized from the estimated
  literal and sequence costs, the first one that compresses carries the
  tables and the others repeat them, a sub-block that does not shrink joins
  its successor, and a tail that never compresses is stored with its repeat
  offsets rebuilt. New `EncoderConfig::with_target_compressed_block_size`
  and `target_compressed_block_size` (`Option<NonZeroU32>`; a value below
  1340 is raised to it and one above 131072 is refused when building the
  compressor, as `ZSTD_CCtx_setParameter` does), `CParameter::TargetCBlockSize`
  for parameter 130 (before, any non-zero value was refused with
  `ConfigError::Unsupported`; `(130, value)` is now accepted and refused
  exactly as the reference does, and its pair reports the raised value),
  and `Parameter::TargetCompressedBlockSize` for the out-of-range error. The
  target replaces the post-sequence block splitter, as in the reference. The
  entropy statistics of a block (`ZSTD_buildBlockEntropyStats`) moved from
  `split_block` to a shared `block_stats` module that also keeps the table
  descriptions, and `sequences::encode_slice` encodes a run of a block's
  sequences. New `tests/compressor_target_block.rs` compares frames with the
  reference across levels -5 to 22, targets from 1 to 131072, sizes up to
  5 MiB, text, noise, constant, structured and mixed inputs, one-shot, slice,
  uninitialized and `Vec` outputs with every capacity boundary, streaming
  with flushes, dictionaries in every attach mode, long distance matching,
  checksums, the block splitters, `maxBlockSize`, every backend and a
  randomized structured corpus; `tests/openzl_binding.rs` now requires
  parameter 130 to match the reference for every value and in the OpenZL
  node's parameter lists; unit tests reach the paths a corpus rarely hits
  (raw and RLE literals, expansion past the header size, the 1.3.4 and 1.4.0
  decoder guards, tables never written). The AFL parameter header gains a
  target (byte 0 `/ 40`), and `scripts/miri.sh` runs the superblock tests.
  A target set on the parallel compressor's configuration is applied
  inside every segment.
- **The decoder accepts every Huffman literal section zstd 1.5.7 accepts.**
  `Decompressor` rejected with `InvalidData { kind: HuffmanStream }` frames
  that `ZSTD_decompress` decodes: the reference's fast four-stream Huffman
  decoder (`HUF_decompress4X{1,2}_usingDTable_internal_fast`, used for
  trees of at most 11 bits and streams of at least eight bytes) checks only
  the regenerated length, so a stream may stop short of its first bit or
  read on into the bytes before it; its pair decoder caps the bits a
  stream's last pair reads; and a treeless block decodes with the decoder
  type of the table it reuses. This was documented as a deliberate
  exception. A section the exact decoder rejects is now decoded again by
  `decompressor::core::huffman::reference`, a scalar port of the
  reference's stream decoders and fast C loops, whose verdict and literals
  stand; the table records the reference's decoder type (`TableKind`: the
  `HUF_selectDecoder` choice for four streams, single symbols for one, pairs
  for a dictionary's tree). Sections the exact decoder accepts decode as
  before, and the port is out of line and runs only on error paths. 19
  fuzz finds from a downstream crate, 67,500 damaged reference frames,
  24,000 damaged dictionary frames and 300,000 synthetic sections now get
  the reference's verdict and bytes (before: 9,838 and 954 of the damaged
  frames were rejected where the reference decodes them). New fixtures in
  `testdata/huffman-stream-ends`, `tests/decoder_huffman_ends.rs`, unit
  tests, and five `fuzz/afl/regressions/decompress/huffman-stream-end-*`
  inputs; `decoder_corruption` now requires the reference's verdict on
  every damaged frame. On x86-64 hosts without BMI2, and 32-bit or
  big-endian ones, the reference itself takes its general path and rejects
  these sections; this decoder follows the fast path everywhere.
- **`EncoderWriter::write` no longer reports a sink failure for input it
  has taken.** When the session had consumed input and delivering the
  compressed bytes then failed (for example with `WouldBlock`), `write`
  returned the error, so a caller retrying the same bytes fed them twice:
  the frame was corrupted, or with `InputSize::Exact` failed with
  `InputSizeMismatch`. `write` now returns the consumed count; the bytes
  stay pending and the next `write`, `flush` or `finish` reports the
  failure if it persists. Failures before any input is taken are returned
  as before. `ParallelEncoderWriter` and the framed `ResourceWriter`
  already behaved this way; tests with a sink that refuses every other
  write now cover all three.
- **OpenZL integration surface.** Everything OpenZL v0.3.0's zstd codec needs
  to reproduce `ZSTD_CCtx` / `ZSTD_DCtx` behaviour byte for byte, additive
  only (no existing item changes meaning):
  - `FrameFormat` (`Standard`, `Magicless`; `ZSTD_c_format` /
    `ZSTD_d_format`) with `EncoderConfig::with_format` and
    `DecoderConfig::with_format`. A magicless frame is the standard frame
    without its four magic bytes; the decoder reads frames from their header
    and no skippable frames. `ParallelCompressor` and the framed compressor
    refuse it with `ConfigError::Unsupported`.
  - `CParameter`: a `(ZSTD_cParameter, value)` pair validated exactly as
    `ZSTD_CCtx_setParameter` does (`TryFrom<(i32, i32)>`, clamped levels,
    `0` = default, bounds, unknown IDs, single-threaded `parameter_unsupported`),
    applied with `EncoderConfig::with_parameter`; `check_memory_cap` is
    OpenZL's "maximum minus three" log cap. New `EncoderConfig` options
    behind it: `with_literal_compression` (`ZSTD_c_literalCompressionMode`),
    `with_dictionary_id`, `with_dictionary_attach` (`DictionaryAttach`),
    `with_force_max_window`, `with_row_match_finder`,
    `with_post_block_splitter`, `with_block_splitter_level`,
    `with_max_block_size`, plus `Switch`. Long distance matching now keeps its
    sizes when its switch changes, as the reference does. New
    `ConfigError::{UnknownParameter, Unsupported}` and `Parameter` variants.
  - `CompressionParams::for_level` (`ZSTD_getCParams`) and
    `DictionaryBuilder::with_level_parameters`, which prepares a
    "standalone" dictionary like `ZSTD_createCDict_advanced(...,
    ZSTD_getCParams(level, 0, size))`. Such a dictionary is accepted by any
    compressor and, as for `ZSTD_CCtx_refCDict`, the compressor's level is
    replaced by the default level when the frame's parameters are resolved.
    `ZSTD_c_forceMaxWindow` now also turns attaching a dictionary off.
  - `decompressor::FrameHeaderInfo` / `FrameKind`
    (`ZSTD_getFrameHeader_advanced`: content size, window, dictionary ID,
    checksum and header size, for either frame format).
  - Streaming with a pledged size and `Operation::Flush` per element, and
    `Compressor::max_compressed_size`, already matched the reference; they
    are now covered by a transcription of OpenZL's encoder node.
  - zstd-ffi: oracle shims for OpenZL's encoder/decoder nodes
    (`mzstd_shim_openzl_*`), `ZSTD_getFrameHeader_advanced` and
    `oracle::set_parameter`. Tests: `tests/openzl_binding.rs`,
    `tests/openzl_config.rs`, and forced-window cases in
    `compressor::core::dict_tests`; the `parameter_parsing` AFL target now
    checks `CParameter` against `ZSTD_CCtx_setParameter`. Specification:
    `architecture/openzl-integration.md`.

- **Faster level 3 on large inputs.** The `dfast` match finder tests its
  candidates with branches instead of selects when the window spans at
  least sixteen times its long hash table (`windowLog >= hashLog + 4`, the
  choice ClickHouse's zstd fork makes): level 3 above 1 MiB, where table
  slots rarely go stale and the branches predict well. Level 4 and small
  windows keep the selects. Output is unchanged, one-shot and streaming:
  both forms accept the same candidates. silesia.tar at level 3 runs 5.8%
  fewer instructions (8582M to 8085M; zstd 1.5.7: 6489M). In lzbench, the
  fastest of three rounds, level 3 compresses at 1.011 of zstd's speed
  against 0.973 for 0.2.11 (single rounds 1.000-1.082 on the loaded host).
- **Faster decoding of large outputs and literal-heavy blocks in AVX-512
  builds, faster `fast` levels.** Output is unchanged: frames stay
  byte-identical to zstd 1.5.7 and every decoder accepts and rejects the
  same streams.
  - The four-stream Huffman loops prefetch, once per round, the output the
    next block will write (`decompressor::core::ahead::WriteAhead`, two
    `prefetchw` hints through `branches`, which the `decompression`
    feature now pulls in). An uninitialized destination was zeroed a
    block's room at a time with nothing to overlap the cache misses; the
    zeroing now finds most lines cached.
  - With AVX-512 features, the fixed-buffer pair loop interleaves streams
    1-3 and decodes stream 4 in a block of its own instead of one stream
    at a time; the compiler still cannot pack the streams into gathers.
    1 MiB of literal-heavy x-ray decodes in 3.25M cycles instead of 3.66M
    (zstd's asm loop: 2.55M).
  - The `fast` match finder starts every full block on the kept full-block
    cursor once a store has one, instead of pushing its first 1024
    sequences into vectors and copying them over; the cursor copies runs of
    up to 32 literals as one chunk instead of calling `memcpy` for runs of
    17-32.
  In lzbench on silesia.tar, the fastest of three rounds against 0.2.11
  in the same rounds and relative to zstd 1.5.7 beside it, decompression
  went from 0.883-0.944 to 0.928-0.953 of zstd's speed (level 1: 0.883 to
  0.933, level 2: 0.906 to 0.933), and compression at the `--fast` levels
  and level 1 from 0.927-0.932 to 0.938-0.951; the other levels moved
  within the host's noise (one pinned vCPU of a Ryzen 9 7950X VDS, native
  builds, 2026-11-09).
- **Read-only token for the CI workflows.** `ci.yml`, `ci-lean.yml`,
  `ci-coverage.yml`, `ci-benchmarks.yml`, `ci-fuzz.yml`, `ci-miri.yml` and
  `ci-sanitizer.yml` now declare `permissions: contents: read` instead of
  inheriting the repository's default `GITHUB_TOKEN` permissions, which
  resolves CodeQL's `actions/missing-workflow-permissions` alerts. None of
  them writes to the repository; the published crate is unchanged.
- **lzbench results in the README.** The external-benchmarks list is replaced
  by an lzbench table: lzbench master `a6fa8aa` (2.4.1) on `silesia.tar`,
  mzstd 0.2.12 against zstd 1.5.7 at levels -5 to 22, with byte-identical
  sizes, the fastest of three rounds. The command, environment, raw output
  of every 0.2.12 and 0.2.11 round and their spread are in
  `docs/benchmarks/lzbench-2026-11-09.md`.
- **Library benchmarks rerun for 0.2.12.** The cold comparison against zstd
  1.5.7 is recorded again (`long-20261109`): compression at a median 1.248x
  C's speed, decompression at 1.517x, over 192 dataset/level pairs each.
  Other tenants loaded the host all day, so the suites ran with 50 samples
  of 6 s after a 3 s warmup; medians agree with the 2026-10-30 run within
  a few percent, while single cases carry a median 95% interval of 5-6%.
  Reports, level pages, charts, environment records and archives are
  regenerated; the 2026-10-30 archives, the main-branch series and the
  Silesia report are removed, and lzbench now covers whole large files.
- **hotpath 0.31 and Criterion benchmarks on hotpath Cloud**, ported from
  mbrotli. The optional `hotpath` dependency is updated to 0.31.0, whose
  Callgrind mode leaves the profiler's own overhead out of the instruction
  counts. `benches/compress.rs` and `benches/decompress.rs` now import
  Criterion through `hotpath::criterion` (a `hotpath` dev-dependency with
  `criterion-0-8`); `cargo bench` behaves as before unless
  `HOTPATH_CRITERION_ITERATIONS` is set. The new `hotpath criterion` workflow
  runs `compress/text-1MiB/mzstd/3` and `decompress/text-4MiB/level-3/mzstd`
  in merged mode and uploads each as its own hotpath Cloud series, pull
  requests through `hotpath-relay.yml`, which now uses
  `hotpath-rs/hotpath-relay` v1.0.0 directly. The published crate is
  unchanged.
- **Simple loops rewritten with iterators**, with no change in behaviour.
  Index and accumulator loops in `entropy::{fse, hist, huf, read, sequences}`,
  `split_block`, `mem`, `fast` (backward extension in the external-dictionary
  and dictionary-match-state scans, through a new private
  `mem::common_suffix`), `shared::xxhash`'s digest, the framing metadata
  checks, the seek reader and the decoder's Huffman fills now
  use `zip`, `take`, `for_each`, `fold`, `any`, `rposition`,
  `take_while().count()`, `fill` and `as_chunks`. Each site keeps whichever of
  a slice and `take` executes fewer instructions; `take` also removes the panic
  branch where it wins, and on a violated length invariant truncates instead of
  panicking. Rewrites that cost instructions or read worse were rolled back and
  these loops stay as they were: `common_suffix` in the hot `double_fast` and
  `lazy` scans (slicing before the loop on every match, up to +7.5%
  instructions at level 3) and in `double_fast`'s dictionary scan (+0.7%),
  `fold` for the Huffman round budget (+0.34% decoding), `filter` in
  `huf::sort` (+8.7% of its own instructions), `fold` in `ldm`'s one-shot XXH64
  (+2.3% of its own), and the histogram merge and `val_per_rank` zips, which
  gained nothing and read worse. `skip`/`take` and checked slices in `fast`'s
  backward extension were tried too and cost +2.8% to +4.3% on a level 1
  external dictionary, so those sites keep slices. `ldm` no longer ports
  `ZSTD_ldm_gear_reset`: the reference hashes into a local and leaves the state
  unchanged, so the call had no effect. Output is byte-identical to
  the previous commit on 47,352 records (850,659,076 bytes): every file of
  `testdata/` and `zstd-ffi/vendor/zstd` at levels -7, -5, -3, -2, -1 and 1 to
  22, streaming sessions, dictionaries, explicit parameters, LDM, parallel and
  framed output, every available backend (SSE2 to AVX-512) on synthetic inputs,
  and decoder results on golden, corrupted and truncated frames.
  `perf stat -e instructions:u`, median of three runs on five files of that
  corpus, AVX-512 host, release binaries with `codegen-units=1`: compression
  -0.009% in total (45 file and level pairs), decompression -0.004% (15 pairs),
  dictionary compression -0.53% (6 cases; `fast` at level 1 -2.3% with an
  external dictionary, -0.7% with an attached one), LDM, streaming and
  checksums -0.005% (4 cases); none of the 70 cases executes more instructions.
  One unit is used because the default 16 move inlining between untouched
  functions: removing the gear reset alone gives -1.38% on LDM at level 3 with
  16 units and -0.0004% with one. With 16 units the totals are -0.007%, -0.004%,
  -0.53% and -0.15%, worst case +0.006%. Callgrind on `profile_compressor
  testdata/alice29.txt` (16 units, AVX2): 3,746,062,454 instructions before,
  3,745,600,282 after. Timing was not measured. Two tests now reach the rare
  branches of `normalize_m2`.

## [v0.2.11](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.11) - 2026-11-03

- **Native builds decode 8-12% faster.** With AVX-512 in the compile-time
  baseline (`-C target-cpu=native` on Zen 4, as lzbench builds), 0.2.9's
  generic `read_header_on` was inlined into the block decoder that also
  holds the sequence loop, and the loop's code took 9% more instructions
  (silesia.tar at `--fast=1`: 1645.0M against 1498.0M per decode, with
  the same branches). The header parser is now kept out of line. Through
  `mzstd_decompress` on silesia.tar (Ryzen 9 7950X, fat LTO, best of 18),
  native builds decode 12% faster at `--fast=5` and `--fast=1`, 9% at `-1`
  and `-9`, 11% at `-3` and 10% at `-19`, ahead of 0.2.5 by 12-32% and
  now ahead of portable builds by 3-6%. Portable builds are unchanged
  (within 1%). This is the `--fast` slowdown lzbench still measured with
  0.2.10 (inikep/lzbench#363). Output and errors are unchanged.

## [v0.2.10](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.10) - 2026-11-03

- **`mzstd_decompress` and `decompress_to_uninit` are fast again with
  `-C target-cpu=native`.** lzbench builds that way, and there 0.2.9
  decoded silesia.tar 2-15% slower than 0.2.5 on a Zen 4 EPYC
  (inikep/lzbench#363). Two separate causes:
  - With AVX-512 in the compile-time baseline, `fearless_simd` dispatches
    every level as AVX-512, so the 0.2.9 switch to AVX2 features for the
    block loops never took effect, and the compiler packed the
    fixed-buffer Huffman pair loop's four streams into gathers. In
    AVX-512 contexts that loop now decodes one stream at a time, each
    refill behind a branch (`pair_rounds_serial`). The decoder then
    contains no gathers.
  - Since 0.2.7, uninitialized one-shot output was zeroed 4 KiB at a time
    by a sequence loop that stopped for more room. Each compressed
    block's room is now zeroed before the block, still at most once and
    never past the frame's declared end, so the block runs the same fixed
    loop as `decompress_to_slice`.

  Measured through `mzstd_decompress` on silesia.tar, one core of a
  Ryzen 9 7950X, fat LTO, best of six. Native builds are 9% faster at
  `--fast=5` and `--fast=1`, 25% at `-1`, 13% at `-3`, 10% at `-9` and 7%
  at `-19`. That is level with 0.2.5 at the `--fast` levels and 13-24%
  ahead of it at levels 1-19. Portable builds gain 4-7% from the zeroing
  alone. A native build still decodes about 5% slower than a portable one
  (see the decoder performance known gaps). Output and errors are
  unchanged.

- **The daily ClusterFuzzLite jobs fit their budgets again.** Corpus
  pruning timed out merging the `parallel` target's corpus: 3387 inputs,
  at about four a second, outgrew the 812 s share that 10800 s gave it.
  Pruning now gets 18000 s, about 1370 s for `parallel`. Batch fuzzing gets
  5 hours instead of 5.5, which together with a build of up to 30 minutes
  ran into the six-hour job limit and got the job cancelled. The published
  crate is unchanged.

## [v0.2.9](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.9) - 2026-10-30

- **Session API in `mzstd-ffi`.** C callers can now compress and
  decompress incrementally through reusable handles: `mzstd_encoder_create`,
  `_reset` (with a pledged size or `MZSTD_CONTENT_SIZE_UNKNOWN`),
  `_process` (`MZSTD_CONTINUE`, `MZSTD_FLUSH`, `MZSTD_END`) and `_free`, and
  the matching `mzstd_decoder_*` functions (`MZSTD_DECODE_PROCESS`,
  `MZSTD_DECODE_FINISH`, a `window_log_max` of `10..=31` or `0` for 27).
  Each process call takes in/out lengths and reports `MZSTD_NEEDS_INPUT`,
  `MZSTD_NEEDS_OUTPUT` or `MZSTD_FINISHED`. Encoder frames are
  byte-identical to `ZSTD_compressStream2` for the same inputs, output
  capacities and operations; the decoder reads concatenated and skippable
  frames as `ZSTD_decompressStream` does. Pointers, lengths, overlaps and
  operation values are validated before use, and a panic poisons the handle
  instead of unwinding into C. A new `session` Criterion benchmark times
  both against zstd's streaming API with reused contexts.

- **The `fast` levels no longer zero a block's room per dense block.**
  Promoting a dense full block to the fixed-size sequence cursor resized
  the store's vectors to a full block and truncated them again every time,
  writing 384 KiB of zeros per 128 KiB block. The store now keeps one
  full-block destination, zeroed once, and the promoted block's entries
  stay in it until the next block. Silesia nci at level -1 with a reused
  context is 5-6% faster (it had fallen 4.5% behind the main branch),
  cyclic Alice 2.4-2.9% at levels -5 to 2. Frames are unchanged.

- **Benchmarks refreshed on AMD, against C and the main branch.** The
  published comparison is a new complete sweep of all 384 encoder and 384
  decoder cases on a Ryzen 9 7950X, and its pages and charts carry a third
  series, the main branch measured beside the working tree
  (`--main-csv` in `level_docs.py`, `plot.py` and `decoder_docs.py`). A new
  `silesia.py` times C, main and the working tree in random order on whole
  Silesia files with reused contexts. The earlier Intel sweep and the
  interim AMD tuning reports are removed. See the
  [benchmark results](docs/benchmarks/README.md).

- **Reused-context and literal-decoding performance without unsafe.** The
  row match finder views its kept tables a row further on at every context
  reset: entries a previous input of similar content left in the
  never-cleared tag table otherwise shared the new input's tags, and on
  repeated Alice frames the greedy and lazy levels 4-10 took up to 6.5%
  longer from finding and dismissing them. The reference salts its hash
  instead (`ZSTD_advanceHashSalt`), at an XOR per hash; the view costs
  nothing per position, so cold searches are unchanged. The
  decoder runs its block loops with AVX2's features on AVX-512 hosts (the
  compiler vectorized the Huffman streams' lookups into gathers there),
  decodes large four-stream Huffman sections into a literal buffer of a
  fixed size that lets the pair loop keep one output position per stream,
  and reads offset bits with one shift. The `fast` match path extends
  backwards with the reference's byte loop, compares a match's first word
  with one bounds test and keeps its sequence cursor's counts in
  registers: 1.4-1.7% faster on Silesia at levels -1 and 1, still 7-8%
  behind the reference there. Encoded bytes remain identical to
  zstd 1.5.7. See the [benchmark results](docs/benchmarks/README.md).

- **Alice performance follow-up without unsafe.** Dense full `fast` blocks
  promote their sequence writer after 1024 sequences, lazy prefix parsing
  uses relative positions, and sequence code/width maps share one lookup.
  The decoder skips zero-width length reads, builds described FSE rows in
  the selected feature context, and continues Huffman pairs into the tails
  before exact stream-end validation.

- **AMD performance tuning without unsafe.** The encoder's block
  pre-splitter runs in the selected SIMD feature context, uses exact 32-bit
  fingerprint arithmetic and keeps its fixed histograms on the stack. The
  decoder borrows compile-time predefined FSE tables and symbol rows, avoids
  an enum-conversion table lookup, and interleaves three Huffman streams
  while decoding the fourth separately. Encoded bytes remain identical to
  zstd 1.5.7.

- **Fixed a false `framed_roundtrip` fuzz crash.** With one-byte chunks the
  target writes a chunk per payload byte plus metadata, which exceeded the
  4096-chunk decode limit of the framed targets. The limit is now 8192, and
  the ClusterFuzzLite input is kept as a regression. The library is
  unchanged.

- **Formal verification against RFC 8878**, ported from mbrotli. Charon and
  Aeneas translate selected Rust items into Lean 4
  (`scripts/extract_lean.py`), and `verification/lean` proves them correct
  against a transcription of RFC 8878 itself, never against the C library:
  the frame header (descriptor, window formula, dictionary ID, content size)
  and the block header on both sides, with round trips from the encoder's
  writers through the decoder's parsers; `Number_of_Sequences` in its
  shortest form and every form the RFC defines; the literals length and
  match length codes, whose encoder picks the only code whose RFC range holds
  each length and whose decoder tables read it back; the offset code tables,
  the default distributions, the initial repeat offsets and the magic
  numbers; the encoder's repeat offset update for every offset value; and the
  FSE `Number_of_Bits` and `Baseline` of every state (Table 21). Each proof
  also shows the translated code cannot panic or overflow on the inputs it
  covers. The transcription checks itself against the RFC's worked examples;
  RFC 8878's Table 18 misprints its last two rows, and the proofs follow the
  RFC's text. `ci-lean.yml` checks that the translation matches the Rust
  source and that the proofs build with only Lean's standard axioms. To make
  the code translatable, `FrameHeader::parse` reads its fields by index,
  `Number_of_Sequences` is read and written by the new `sequence_count` and
  `write_sequence_count`, and the encoder's frame header is written from a
  `FrameHeaderFields` value; behaviour and output are unchanged.

- **hotpath Cloud with Callgrind**, ported from mbrotli. New opt-in
  `hotpath-callgrind` and `hotpath-cloud` profiling features, and the
  optional `hotpath` dependency is updated to 0.29.2. The new
  `profile_compressor` example drives the encoder at levels -5 to 22 on
  repeated text, on a 17-byte input and on an optional corpus. The
  `hotpath benchmark` workflow runs it on Alice for every push to `main` and
  pull request in merged mode: natively for timing and allocations, then
  under Callgrind for instruction counts, in one report. It uploads the
  report to hotpath Cloud (pull requests through `hotpath-relay.yml`),
  judged by `hotpath/policy.toml`. The published crate is unchanged apart from the
  example.

- **Continuous fuzzing with ClusterFuzzLite**, ported from mbrotli.
  `fuzz/libfuzzer` wraps all 14 AFL target bodies (11 stable, 3 framed) as
  libFuzzer targets, which `.clusterfuzzlite/build.sh` builds with
  AddressSanitizer, debug assertions and overflow checks and seeds from the
  AFL corpora and committed regressions. Pull requests that touch code get a
  ten-minute run on the changed code (`ci-cflite-pr.yml`). A daily workflow
  runs 5.5 hours of batch fuzzing, then corpus pruning and a coverage report
  (`ci-cflite-cron.yml`). `ci.yml` lints the adapters. The published crate
  is unchanged. The coverage build calls `cargo build` directly, because the
  image's cargo wrapper turned `cargo fuzz build` into a build of the root
  crate, so no targets were built. Pruning gets 10800 s instead of 600 s,
  which timed out merging the first target's corpus. `run_fuzzers` steps
  declare `language: rust`.

- **Miri and AddressSanitizer workflows**, ported from mbrotli and run on
  every `v*` tag or on demand. `ci-miri.yml` runs `scripts/miri.sh`, which
  interprets only the tests that reach `unsafe` in dependencies: the
  `fearless_simd` vector kernels (`opt_count` match-length scans, the row
  finder's tag masks, the decoder's shuffle wildcopy and sequence execution
  around it) on the scalar, SSE2, SSE4.2 and AVX2 backends, plus AVX-512
  when the runner supports it (`MIRI_TARGET_CPU=native` in CI), and the
  `borrowed-buf` uninitialized output of both codecs. Tests are named
  exactly and each run checks its pass count. `ci-sanitizer.yml` runs every
  integration test with `framed`, then the same kernel modules natively,
  under `-Zsanitizer=address` with LeakSanitizer. Tests that leaked their
  inputs or `&'static` dictionaries through `Vec::leak`/`Box::leak` now
  borrow locals or a `static OnceLock`; the two tests that forget an
  owning guard on purpose run in a separate step without leak detection.
  Under `cfg!(miri)` the `opt_count` window
  test keeps only lengths next to 16-byte boundaries and
  `compress_to_uninit_writes_the_one_shot_frame` compresses 2 KB; native
  runs check a superset of the previous window cases.

## [v0.2.8](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.8) - 2026-10-20

- **Framed containers (`framed` feature).** `mzstd::framing` ports
  mbrotli's structured framing API one to one — `FramedCompressor` with
  borrowed one-shot input, native and owned sessions, resource guards,
  `FramedWriter`/`ResourceWriter` and `FramedEncoderReader`;
  `FramedDecompressor` with owned, appended and sliced one-shot output,
  event sessions, `FramedReader` and the random-access `FramedSeekReader`;
  resources, metadata (resource, footer, global, repeated), padding,
  hidden resources, explicit dictionary references, a central directory and
  a footer. In place of RFC 9841's Brotli wire format the container is made
  only of Zstandard frames: visible resource chunks are regular frames,
  byte-identical to `ZSTD_compress2` of each chunk, so `zstd -d` prints the
  visible resources; headers, metadata, hidden resources and the directory
  live in skippable frames; and the container ends with a seek table in
  zstd's `contrib/seekable_format` layout. Tests check every container
  against `ZSTD_decompress` and the contrib seekable decoder, which
  `zstd-ffi` now builds as an oracle (along with the contrib seekable
  compressor, the benchmarks' baseline). The fuzz package's opt-in
  `experimental` feature is replaced by `framed`, which gates the
  `framed_encode`, `framed_decode` and `framed_roundtrip` targets. The
  format is specified in `architecture/framing.md`; the API may change in
  patch releases while the feature is opt-in.

- **Clarified `ParallelTaskQueue` documentation.** Stopped executors can
  leave `wait`, the blocking reader and writer and the writer's finishing
  waiting indefinitely; dropping queue handles or tasks reports closure or
  abandonment when the session observes it. Tasks executors already hold
  must still be run or dropped.
- **Parallel batches over random-access sources.**
  `ParallelCompressor::prepare_source` plans a batch over a
  `RandomAccessSource` instead of a borrowed slice, as mbrotli's does, and
  returns an `OwnedParallelBatch` whose tasks are `'static`, so they run on
  detached threads or any executor. Each task reads its segments and their
  overlap into one reused buffer; the frame is byte-identical to
  `prepare_slice` over the same bytes. `ArcBytesSource` (shared `Arc<[u8]>`),
  `SeekSource` (any `Read + Seek + Send` reader behind a mutex) and
  `FileSource` (positional reads of a regular file) implement the trait,
  and `SourceIdentity` lets a source carry a version token. `finish` checks
  that the source's length and identity are unchanged
  (`ParallelEncodeError::SourceChanged`) and, for a frame with a checksum,
  reads the source once more to hash it. Source failures are
  `SourceMetadata` and `SourceRead { segment }`, carrying the `io::Error`
  in a `SourceIoError` so the error stays `Clone + Eq`.

## [v0.2.7](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.7) - 2026-10-18

- **Faster Huffman tables for small inputs.** The literal table's sort
  (`HUF_sort`) no longer places symbols that do not occur: the reference
  sorts them into a last bucket of their own, so the other symbols' order
  is unchanged, and counting them was the longest chain of increments to
  one bucket. One array replaces the reference's start and cursor per
  bucket, since a bucket ends where the next lower one starts. The
  quicksort for buckets from count 164 up (`HUF_simpleQuickSort`) keeps
  waiting ranges on a fixed 28-entry stack of byte pairs instead of
  recursing, and its insertion sort stays hand-written: the standard
  library's stable sort, tried for it, linked about 1,200 instructions of
  driftsort for `Node` that runs of at most nine nodes never reach. The
  sort's stack frame shrank from 1,248 to 496 bytes. On histograms of
  256-byte and 1 KiB slices of the test corpora the sort took 0.12-0.25 µs
  instead of 0.16-0.77 µs, and 0.19-0.78 µs instead of 0.32-0.82 µs on
  16 KiB and 128 KiB ones (an ad hoc timing loop, not checked in).
  Compressing zstd's 1189-byte `http` file took 8.5% less time at level 1,
  6.2% at level 3, 2.4% at level 9 and 7.3% at level 19 (Criterion,
  `benches/compress.rs`, against the previous commit in back-to-back runs
  on an Apple M5 Pro); 1 MiB inputs are unchanged. Frames are
  byte-identical: new tests compare the sort with a verbatim port of
  `HUF_sort` and the quicksort with the recursive one on heavily tied
  counts, and a rebuilt table drops symbols that no longer occur.
- **Faster fast and dfast levels (-131072 to 4).** The fast search tests a
  candidate on a filling table by clamping its offset into the history and
  loading its bytes there, which needs neither a branch nor a stand-in
  word; a clamped offset never matches, so the reference's matches are
  found. The select it replaces rebuilt a stand-in's address at every
  position. Both searches now prefetch the input when their step grows,
  as the reference does. Against the previous commit, level -5 took 2-18% less
  time, level 1 0.3-15%, level 2 0.3-14% and level 3 1-11% on 1 KiB to
  1 MiB of text, binary and long-literal data (1 MiB of text at level 3
  unchanged), with the largest gains on small inputs; level 4 moved by -3% to +1% (one reused context per input,
  interleaved runs of both builds on an Apple M5 Pro). 1 MiB of binary data
  at level 2 measured 5% slower, as it does with dfast untouched: code
  placement, not the loop. Frames are byte-identical. Clamping dfast's
  candidates too was up to 18% faster on single small blocks but up to 16%
  slower on multi-block inputs, and was not kept.
- **Fixed an x86 slowdown in the fast and dfast levels.** On x86 the
  compiler split the clamped candidate test above back into two branches,
  the range test mispredicting on text while the table fills: Alice and
  1 MiB of text took 5-17% longer at levels -5 to 2 than before the
  change (i7-13700KF, interleaved process pairs). The test now folds both
  conditions into one value, which restores the previous time on text and
  keeps a 1-5% gain on 64 KiB of binary and random data. dfast's inlined
  match-length compare, also measured 3-6% slower on text at levels 2 to
  4 on x86, was reverted. Frames are byte-identical.
- **NEON tag mask for the row match finder.** 16-slot rows (levels 5 to 9
  on inputs whose window exceeds 16 KiB) narrow their tag compare to four
  bits per slot with `vshrn`, the reference's `ZSTD_row_getNEONMask`,
  instead of emulating a byte-to-bit mask NEON lacks. The intrinsics run
  in a `fearless_simd::kernel!`; mzstd's source stays free of `unsafe`.
  Levels 5 and 7 took 1-6% less time on 64 KiB and 128 KiB of text and
  binary data on an Apple M5 Pro. The reference's 32- and 64-slot NEON
  masks and a NEON match-length kernel measured no faster than the
  portable code and were not kept. x86 is unchanged.
- **The Huffman encoder no longer zeroes its code table.** The 2 KiB of
  packed codes are built with `array::from_fn`, so each entry is written
  once and the `memset` in front of the fill is gone.
- **Compiled-in table widths for small inputs at the fast levels.** The
  `fast` search compiles in the hash widths of the reference's defaults
  for inputs up to 128 and 256 KiB (minimum match and hash log (5,12),
  (5,13) and (6,14), levels -5, -1 and 1), together with the window's
  first index, for blocks whose prefix starts the window (one-shot frames
  and a fresh context's first frame); other prefixes keep the generic
  loop. Before, only the large-input widths were compiled in, so Alice
  and every 64 KiB input ran the generic loop. Its short literal runs are
  appended straight from the input as one 16-byte chunk, without a stack
  copy or an overflow test (`store_seq_wild`). Cold one-shot calls on
  Alice take 3-5% less time at levels -5, -1 and 1, and 64 KiB inputs
  1-6% less (i7-13700KF, 10 interleaved process pairs per case); the fast
  kernel executes 9% fewer instructions. About 30 KB of code.
- **dfast's table widths are compiled in, one function per width.** The
  six (minimum match, hash log, chain log) sets the default parameters
  give on inputs up to 64 KiB, 256 KiB and above, at levels 2 to 4, each
  run in a separate `#[inline(never)]` search function, so their shifts
  are immediates and their table bounds constants. Inlined side by side,
  LLVM had merged the instances back into one loop with run-time widths,
  which is why the compiled-in widths once measured no faster. The first
  word of a match length is compared inline again, now neutral to 3%
  faster inside the separate functions. After a match, dfast loads the
  word and long-table slot where the match ends and prefetches their
  candidates before the backward extension and the sequence store, so the
  next search no longer waits for them (the kernel is bound by the latency
  after each mispredicted match, not by its instruction count), and short
  literal runs are appended straight from the input as fast's are.
  Together, Alice takes 5% less time at level 2 and 7% at level 3, 1 MiB
  of text 5% at levels 3 and 4 and random data 3% (12 interleaved pairs).
  About 160 KB of code over the four x86 SIMD levels; the 44-byte text at
  level 3 is 1.5-3% slower (0.5 µs calls).
- **The row match finder is chosen once per block.** greedy, lazy and
  lazy2 with the row finder picked among nine (minimum match, row size)
  searches at every searched position, and each parser inlined all nine.
  The search is now picked when a block starts, so each parser inlines
  one. Levels 8 to 12 take 1-2.5% less time on Alice and 1 MiB of text,
  with 6-8% fewer mispredicted branches; greedy and lazy are unchanged.
  The dictMatchState parsers keep the per-search choice. About 570 KB of
  code.
- **Cold calls no longer zero tables they may never use.** The Huffman
  table, the three sequence tables and the optimal parser's state are
  allocated on their first write (a private `LazyBox`: an unwritten table
  reads as one shared all-zero value, as the reference leaves its
  workspace untouched until a block writes it). The engine is built once
  instead of copied, and is 2 KB smaller. Empty input compresses in half
  the time (289 to 145 ns at level 1), the 44-byte text 30-40% faster at
  levels -5 to 9, 64 KiB inputs 1-11% faster; a 44-byte call executes
  5.6K instructions instead of 17.6K (zstd: 6.0K).
- **The block pre-splitter is compiled per sampling rate and hash log**,
  as the reference's `ZSTD_GEN_RECORD_FINGERPRINT` does, and its distance
  loop vectorizes: `ZSTD_splitBlock` executes 40% fewer instructions,
  below the reference's, and 1 MiB of text takes 2.7% less time at
  level 9, 1 MiB of repeated bytes 4-8% less at levels 3 to 19.
- **The decoder no longer zeroes output ahead of each block.**
  `decompress` and `decompress_into` zeroed a whole block of room before
  decoding a compressed block into it. Sequences of 1 KiB or more, a
  block's trailing literals and literal-only blocks are now appended to
  the vector, so their bytes are written once, and room for shorter
  sequences is zeroed 4 KiB at a time as the sequence loop reaches it. A
  `BlockOutput` trait carries both kinds of destination; the sequence loop
  is compiled for fixed destinations (`decompress_to_slice`, streaming
  history), which keep the previous loop, and for growing ones, which
  leave it for a cold path when a sequence needs more room. 1 MiB of text
  decodes 8-16% faster, the 64 KiB binary corpus 14-22% (now faster than
  zstd at every level) and 1 MiB of repeated bytes 10-19%.
  `decompress_to_uninit` zeroes on demand, a chunk at a time.
- **Faster Huffman literal decoding.** The four-stream pair loop follows
  the reference's fast loop: 11-bit pair tables (half the size and build
  cost), five lookups per refill and two-byte stores whose window the
  compiler proves from the row's two-bit symbol count, and refills clamped
  instead of bounds checked: 13.2 instructions per lookup instead of 17.7
  (zstd: 11.25). The single-symbol loop stores symbols straight into
  fixed-size chunks of the four outputs instead of gathering them in an
  array that spilled to the stack (8.8 per symbol instead of 11.6; zstd
  8.2). Single-symbol tables are filled by weight in fixed-size runs
  after a counting sort (`HUF_readDTableX1_wksp`), weight streams decode
  four symbols per refill, and sequence FSE tables are spread without
  per-cell tests when no symbol has a "less than one" probability
  (`ZSTD_buildFSETable_body`): reading a Huffman tree costs 35% fewer
  instructions, a sequence table 20%. Alice and 1 MiB of text decode
  3-5% faster at levels 1 to 19. These table builds were measured slower
  on 2026-10-15; that run compared builds whose unchanged sequence loop
  moved by ±1.6% instructions with code placement, which this
  measurement controlled for.
- **The extDict fast finder selects its segment without a branch.**
  Streams use it once their buffer wraps (most blocks of a long stream at
  the fast levels). It picks the segment holding a hash-table candidate
  with `select_unpredictable` (the reference's `idxBase` select) and
  extends matches backwards inside that segment without a per-byte
  segment test. Mispredicted branches fall by a quarter on a 4 MiB stream
  at level 1, which compresses about 2% faster (`stream/mixed-4MiB`;
  levels -5 and 1, random data 3%).
- **Predefined sequence tables are built once per decoder.** A frame
  start forgot every sequence table, so each frame that used the
  predefined distributions rebuilt all three. A slot now remembers that
  its entries hold the predefined table until an RLE or described table
  overwrites them, as the reference points at static tables. Decoding
  1,000 small dictionary-compressed records one frame at a time takes 13%
  less time (27% fewer instructions); larger inputs are unchanged.
- **`EncoderWriter` no longer copies every block twice.** It offered each
  session call 128 KiB of output room, a few hundred bytes less than a
  full block's compress bound, so every block was compressed into the
  session's internal buffer and copied out by the flush stage. It now
  offers `ZSTD_CStreamOutSize` (131,591 bytes), into which full blocks are
  written directly. 4 MiB of random data written in 64 KiB pieces
  compresses 10% faster at level 1 and 6.5% at level 3 (17% fewer
  instructions); frames are unchanged.
- **AFL regressions cover the benchmark inputs.** The comparison
  benchmark's eight inputs at its 24 levels replay through the
  `differential_c` and `decode_roundtrip` bodies
  (`fuzz/afl/tests/benchmark_corpora.rs`; the 1 MiB inputs are cut to the
  targets' 256 KiB cap), the 44-byte text and empty input at every level
  are committed regressions, and `prepare-seeds.sh` adds Alice at one
  level per strategy to the campaign seeds.
- **Benchmarks.** Both comparison suites were rerun on this release
  (`enc-20261018`, `dec-20261018`); the previous run's archives were
  replaced. Compression runs at a median 1.112x zstd's speed, faster in 166
  of 192 dataset/level pairs, against 1.086x and 159 for the tree before
  these changes swept the same day; decompression at 1.111x, faster in 147,
  against 1.032x and 122. Every case that looked slower in the sweep was
  rerun as interleaved process pairs and was not.

## [v0.2.6](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.6) - 2026-10-16

- **Decoder output into uninitialized memory.** `DecoderSession` and
  `DecoderSessionOwned` have `process_uninit`, and `Decompressor` has
  `decompress_to_uninit` and `decompress_with_dictionary_to_uninit`, as in
  mbrotli. Each takes `&mut [MaybeUninit<u8>]`, such as
  `Vec::spare_capacity_mut`, and writes exactly the bytes it reports,
  nothing past them; a session's `DecodeFailure` has written exactly its
  `produced` prefix. Bytes, counts, statuses and errors match `process`,
  `decompress_to_slice` and `decompress_with_dictionary_to_slice`, and
  `process` and `process_uninit` may be mixed on one operation. The crate
  stays free of `unsafe`. Sessions only ever copy finished output out of
  their history, so `process_uninit` writes the caller's memory once and
  never zeroes it. The one-shot direct path reads its output back as history,
  so it zeroes the destination through `borrowed-buf` one block ahead of the
  decoder and never past a frame's declared end; raw and RLE blocks are
  written once without zeroing. The `decompression` feature now pulls in
  `borrowed-buf`. The decoder is generic over its destination rather than
  matching on it, so `process` runs the code it ran before: streaming 4 MiB
  of mixed data took 2.81 ms against 2.84 ms before the change (Criterion,
  `benches/decompress.rs`, Apple M5 Pro). Against `decompress_to_slice`,
  `decompress_to_uninit` took 0.97-1.05 times as long on 4 MiB of text and
  binary at levels 1, 3 and 19 and on a 12 MiB LDM frame, and the same on
  random data; `process_uninit` took 2.83 ms against 2.81 ms for `process`.
  New Criterion cases `mzstd-uninit` cover both paths.
- **`mzstd_decompress` no longer zeroes the destination.** The C ABI views
  the caller's buffer as `MaybeUninit<u8>` and calls
  `decompress_to_uninit`, so on success no byte past the result is written.
  `mzstd-ffi` drops its `borrowed-buf` dependency. On
  `mzstd-ffi/benches/one_shot.rs`, 256 KiB of random data decodes in
  2.93 µs instead of 3.84 µs and 1 MiB of text 0-2.5% faster. The
  large-literal corpus is 2-4% slower, and a 64-byte frame takes 30 ns
  instead of 25 ns at level -5 and 1.5-3% longer at other levels.
- **Fix `FrameMode::Single` with skippable frames.** A single-frame
  operation skipped skippable frames and kept waiting for a Zstandard frame,
  unlike `ZSTD_decompressStream`, which reports a frame complete after
  either kind. A trailing skippable frame, or a stream made only of
  skippable frames, failed with `UnexpectedEndOfInput` although zstd reads
  it, and a skippable frame followed by a Zstandard frame decoded both in
  one member where zstd stops after the skippable one. `Single` now ends
  after exactly one frame of either kind: a skippable frame finishes the
  operation with no output and leaves what follows unconsumed (one-shot
  calls report it as `TrailingData`). Sessions, one-shots and the `io`
  adapters change alike; `FrameMode::Concatenated` is unchanged. Regression
  tests compare member-by-member decoding with the reference through the
  new `zstd_ffi::oracle::decompress_first_frame`.
- **`0` restores a compression parameter's default.** Every numeric
  `with_*` setter of `CompressionParams` and `LdmParams` stores `0` as
  unset, as `ZSTD_CCtx_setParameter(.., 0)` does. The last value given now
  wins, and a caller translating zstd-style parameters can apply each one
  directly in its loop instead of collecting them in `Option`s first.
  Before, `with_window_log(0)` stored `Some(0)` and `Compressor::new` rejected
  it as out of range, and no setter could clear a value. `0` was already
  accepted by `with_target_length` and `LdmParams::with_hash_rate_log` and
  meant the default there, so no frame changes.
- **Tests and fuzzing.** `tests/decoder_uninit.rs` compares the new
  methods with their initialized counterparts across corpora, levels, input
  chunks, output windows, failures, frame sequences and dictionaries, with
  sentinels past every reported length. The AFL decoder targets alternate
  `process` and `process_uninit`, and `decompress` checks
  `decompress_to_uninit`; `parameter_parsing` accepts a zero window log.
  The architecture adds a
  [decoder uninitialized output](architecture/decoder-uninit-output.md)
  specification.

## [v0.2.5](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.5) - 2026-10-15

- **Faster fast levels (-5 to 2).** The hash widths of the default
  parameters for inputs above 256 KiB are compiled in, which turns the hash
  shift and table mask into constants, and a candidate's validity is
  checked with a branch once the history before a block is several times
  the table's size, where that branch predicts well (the branch-free check
  stays for blocks whose table is still filling). On the first 20 MB of
  Silesia (`silesia.tar`, warm contexts) levels -5 to 2 compress 5-10%
  faster. Frames are unchanged.
- **btlazy2 (levels 13-15) is as fast as zstd.** The binary-tree walk picks
  the side to descend with a branch, as the reference does, instead of a
  branch-free select: the walk is a chain of dependent cache misses, and a
  predicted branch starts the next node's load before the comparison that
  picks it resolves. On the first 5 MB of Silesia levels 13 and 15
  compress 17% and 21% faster. Frames are unchanged.
- **Sessions without a dictionary are small again.** `PreparedDictionary`
  keeps its tables behind one `Box`, so it is pointer-sized and an
  `EncoderSessionOwned` (default `D = PreparedDictionary`) no longer reserves
  about 8 KiB inline for a dictionary it may not have: 40 bytes instead of
  8192 on 64-bit targets. The public API is unchanged.
- **Benchmarks.** Both comparison suites were rerun on this release; the
  previous run's archives were replaced.

## [v0.2.4](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.4) - 2026-10-15

- **Dictionaries.** `mzstd::dictionary` reads raw-content and
  Zstandard-format dictionaries (`DictionaryContent::{Auto, Raw, Zstd}`).
  `DictionaryBuilder` prepares a `PreparedDictionary` for one
  `EncoderConfig`, and `Compressor` gains `compress_with_dictionary`,
  `compress_with_dictionary_into`, `_to_slice`, `_to_uninit`,
  `start_with_dictionary`, `into_session_with_dictionary` and, with `std`,
  `writer_with_dictionary` and `reader_with_dictionary`; a dictionary
  prepared for another configuration (frame options aside) is
  `EncodeError::DictionaryMismatch`. Frames are byte-identical to zstd
  1.5.7's `ZSTD_compress2` and `ZSTD_compressStream2` after
  `ZSTD_CCtx_loadDictionary_advanced`: the dictionary's own tables and
  parameters (tagged fast/dfast tables), the reference's choice between
  attaching the dictionary and copying its tables, dictMatchState variants
  of every match finder (fast, dfast, greedy/lazy/lazy2 with hash chains and
  rows, btlazy2, btopt, btultra, btultra2), the dictionary's entropy tables,
  repeat offsets and ID, and the optimal parser's first-block statistics
  seeded from them. One exception, found by fuzzing: with a dictionary whose
  literal or match length table omits its last symbols, the reference's
  optimal parser reads uninitialized memory and its frames vary from run to
  run; mzstd's stay deterministic.

- **Dictionary decoding.** `DecodeDictionary` parses dictionaries as
  zstd 1.5.7's `ZSTD_DDict` does, rejected exactly when the reference
  rejects them; a `PreparedDictionary` decodes too, through
  `DictionaryRef::Prepared`, without a second copy of its bytes.
  `Decompressor` gains `decompress_with_dictionary`, `_into`, `_to_slice`,
  `start_with_dictionary`, `into_session_with_dictionary` and, with `std`,
  `reader_with_dictionary`/`writer_with_dictionary`. A frame naming another
  dictionary ID fails with the new `DecodeError::DictionaryMismatch`
  (`DictionaryUnsupported` still reports one decoded without a dictionary).
  `EncoderSessionOwned` and `DecoderSessionOwned` gain a defaulted type
  parameter for the dictionary they own. Decoding without a dictionary is
  unchanged.

- **Parallel segments are primed with the input before them instead of
  compressing it.** For fast, dfast, greedy, btopt, btultra and btultra2,
  each segment loads its overlap as a raw-content prefix, the way ZSTDMT
  primes a job (`ZSTD_compressBegin_advanced_internal` with
  `ZSTD_dtlm_fast` and `forceWindow`; checked byte-identical against
  `ZSTD_CCtx_refPrefix` with `ZSTD_c_forceMaxWindow` at every level, LDM
  included), where the overlap used to be compressed and thrown away.
  Lazy, lazy2 and btlazy2 still compress it: loading made them up to three
  times slower on random input (lazy, lazy2) and 9% slower on text
  (btlazy2). Overlap sizes are unchanged. With four threads and 4 MiB
  segments on 16 MiB of text, binary, random and mixed data and on the
  vendored zstd sources (i7-13700KF, `benches/parallel.rs`
  `parallel-corpora`, new): levels 18-22 run 15-27% faster (binary level
  19: 2.34 s instead of 2.77 s) with frames 0.01-0.27% larger, levels 1-5
  up to 27% faster and levels 16-17 1-7% faster with frames within 0.12%;
  levels 6-15 are unchanged. Parallel output changes; serial output does
  not. Each stream segment's buffer is now allocated once at its full size,
  and batch assembly reserves the frame.

- **Cheaper Huffman code packing.** Literals packed their codes symbol by
  symbol with a branch; the packing is now branch-free over the whole
  alphabet in the backend's feature context, which matters for a
  dictionary's 256-symbol table (one 107-byte record with a dictionary: 9.2k
  instructions instead of 11.5k). Output is unchanged.

- Measured against 0.2.3 on the Criterion suites (`benches/compress.rs`,
  `benches/decompress.rs`, pinned to one core, alternating runs): every
  compression and decompression case without a dictionary is within ±2%,
  and 64-byte and 1 KiB inputs execute 0.3% more instructions per call.
  Compression with a dictionary (`benches/dictionary.rs`, trained 64 KiB
  dictionary, JSON-like records) runs at 0.85-0.91x zstd 1.5.7's time at
  levels 16 and 19 on 100 and 1000 records, 1.09-1.19x at levels 1-9, and
  1.20-1.29x for a single 107-byte record.

- New fuzz target `compress_dictionary` and `decode_dictionary`, and the
  `dictionary` Criterion benchmark; the `parallel` benchmark gains a
  per-level group.

## [v0.2.3](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.3) - 2026-10-15

- **Faster fast and double-fast match finding (levels -131072 to 4).**
  Candidate validity is a select between the candidate's bytes and a
  stand-in word that can never match (the reference's
  `ZSTD_match4Found_cmov`), so only equality branches; this removed most of
  the finders' branch mispredictions. Blocks that cannot read below the
  prefix take a specialization with prefix-relative positions, hash slots
  are held as cell references, and exit tests share the bounds checks of the
  loads they guard. Frames remain byte-identical to zstd 1.5.7.

- **Faster lazy finders (greedy to btlazy2).** Row tables are viewed from
  a 64-byte boundary as the reference's workspace aligns them (half of the
  tag rows used to straddle cache lines); search state is built once per
  block; the row update checks one range per run and steps through a
  constant table; collected candidates are prefetched as in the reference;
  btlazy2's tree walk counts short runs inline, hands long ones to the
  vector scan, and picks its side without a branch.

- **Faster optimal parser (btopt, btultra, btultra2).** A per-block
  `Finder` precomputes the search's parameters, the tree update runs out of
  line, the walk exits early when the first candidate is outside the window,
  hash cells are prefetched four positions ahead, long literal runs refresh
  all literal weights at once, and the position and match tables are sized
  to what a block can use. Levels 16-22 now run faster than zstd 1.5.7 on
  every dataset of the comparison corpus.

- **Cheaper sequence coding.** `fill_codes` builds the codes, extra-bit
  counts and the three code histograms in one pass, `sequences::encode`
  adds each sequence's extra bits with one write when they number fewer
  than 31, and the bit writers and FSE table build drop their bounds checks.
  The sequence encoder now executes fewer instructions than the reference's.

- Updated [benchmarks](docs/benchmarks/README.md) for this working tree
  (2026-10-14): compression median 1.092× zstd 1.5.7 (was 1.000×), faster in
  158 of 192 dataset/level pairs (was 96); decompression median 1.022×, with Alice 0.92× (was 0.89×) and cyclic
  Alice 0.85× (was 0.82×). All frames remain byte-identical to zstd 1.5.7.
  Text at the fastest compression levels and compressible-text decoding
  remain slower than C.

- **Faster literal and sequence decoding.** Huffman pair tables are built
  from one series per code length with one add per row (3.4x fewer
  instructions), sequence bit counts carry their range so reads need no
  masking, the first chunk of a long-offset match copy and the Huffman fast
  loops' refills need no bounds checks.

## [v0.2.2](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.2) - 2026-10-14

- **A session holds a first `End` call to its declared size.** With
  `InputSize::Exact(n)`, a session whose whole input arrived in one
  `Operation::End` call of any other length used to write a complete frame
  for that length, as `ZSTD_compressStream2` does when it replaces the
  pledged size. It now fails with `EncodeError::InputSizeMismatch`, like
  every other contradiction of a declared size, so a truncated or overlong
  input never yields a frame. Frames whose input matches its declaration
  are unchanged and still byte-identical to zstd 1.5.7.

- **`process_uninit` and `compress_to_uninit` write in place.** Both used to
  allocate and zero a temporary buffer as large as the destination on every
  call, then copy the result over. The encoder now writes into the caller's
  `MaybeUninit` memory directly, zeroing it only just ahead of each block it
  writes there (tracked with `borrowed-buf`, without `unsafe`), and copies
  buffered output in. Bytes, counts, statuses and errors are those of
  `process` and `compress_to_slice`. As with those, bytes past the reported
  output may now hold zeros or scratch bytes; only the reported prefix is
  meaningful. The `encoder_session` and `output_capacity` fuzz targets cover
  both paths, and `benches/compress.rs` times them: with 128 KiB outputs
  over 1 MiB of mixed data in 16 KiB chunks, `process_uninit` at level 1
  takes 1.25 ms (was 1.35 ms; `process` 1.26 ms), and with 4 KiB outputs
  1.22 ms (was 1.28 ms). `compress_to_uninit` of 1 MiB of text is 1-2%
  faster (level 3: 1.334 ms, was 1.350-1.363 ms). Measured with
  `cargo bench --bench compress -- 'stream-output|compress_to_uninit'` on
  Apple Silicon (aarch64-apple-darwin); output is identical.

## [v0.2.1](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.1) - 2026-10-14

- **Reuse the Huffman tree during depth selection.** Optimal-depth trials
  restore leaf lengths from the original internal nodes instead of sorting
  and rebuilding the same tree for each depth. Table selection and encoded
  bytes remain identical to zstd 1.5.7.

- **Less work on incompressible blocks.** After a failed Huffman attempt,
  raw literals that already exceed the block's compression threshold cause
  an early raw-block decision. This avoids copying a literals section and
  encoding sequences that would be discarded. Short output buffers retain
  their existing error behavior, and frames remain byte-identical to C.

- **Simpler fast/dfast candidate checks.** Bounded reads from the searchable
  history reject stale indices and guard the comparison word with one range
  check. The search order and minimum-match specializations are unchanged.

- **Wider match comparisons.** Fast, double-fast and lazy search share a
  word-first, 128-byte scan in the selected SIMD backend. On AVX2 it tests
  four vectors together, then resolves the first differing word. Short
  matches and bounded tails keep their exact bytewise semantics.

- **Less output initialization in cold compression.** `compress` and
  `compress_into` reserve the same capacity but initialize the output of
  inputs larger than 128 KiB one block at a time, reusing unwritten room.
  The RLE check uses bulk slice comparison. Frames remain byte-identical
  to zstd 1.5.7; caller-owned slices keep their exact capacity semantics.

- **Faster empty and tiny inputs at levels 11-22.** The optimal parser's
  position and match tables are sized per block on first use
  (`min(block + 3, ZSTD_OPT_SIZE)` entries) instead of being filled to
  4099 entries at every frame start. Frames are unchanged.

- Updated [compression benchmarks](docs/benchmarks/encoder-comparison.md)
  for the final working tree: 384 measurements, median speed relative to C
  1.000×, with lower mean latency in 96 of 192 dataset/level pairs. All
  frames remain byte-identical to zstd 1.5.7. Large text remains slower;
  the aggregate does not establish an overall lead.

- **Faster `Decompressor::decompress` and `decompress_into`.** Raw and RLE
  blocks are appended in one pass instead of zeroing room and copying over
  it; frames that declare a content size are decoded into a vector cut at
  their end, so neither slack nor spare capacity is kept (a declared frame's
  vector now has exactly its length as capacity); capacity doubles, bounded
  by the frame, and a declared size is reserved up front up to 32 bytes per
  unread input byte. 1 MiB of random data decodes in 20.1 µs (was 43.8 µs;
  zstd 1.5.7 20.6 µs), 64 KiB in 1.01 µs (was 1.82 µs; zstd 1.79 µs). Errors
  are unchanged: a frame that overruns its declared size is re-decoded uncut
  to report the same `ContentSizeMismatch`.
- New cold comparison against zstd 1.5.7 in `benchmarks/comparison`
  (its own workspace): mbrotli's eight datasets, including Alice in
  Wonderland (`testdata/alice29.txt`), at levels -5, -1 and 1-22, with
  byte-identity preflight, CSV export, and generated per-level pages,
  per-dataset charts and run reports in `docs/benchmarks/`, laid out as
  mbrotli's benchmark documentation. See `docs/benchmarking.md`.

## [v0.2.0](https://github.com/M-Compressors/mzstd/releases/tag/v0.2.0) - 2026-10-13

- **Breaking:** parallel streaming sessions are rebuilt around a window
  and a non-blocking `process`. `ParallelCompressor::start(stream, window)`
  returns a `ParallelEncoderSession` and its `ParallelTaskQueue`;
  `into_session(stream, window)` returns the owned
  `ParallelEncoderSessionOwned` (with `into_compressor`). Sessions have
  `process`, `flush` and `finish`, which report the new
  `ParallelEncoderStatus` (`NeedsInput`, `NeedsOutput`, `Pending`,
  `Finished`) in a `ParallelProgress`, and `wait`, which blocks for one task
  completion. `window` bounds the segments queued, running or awaiting
  delivery, and so the session's memory; a full window reports `Pending`.
  Each full segment becomes a task on the queue, which executors drain with
  `for task in queue { task.run() }` (`recv` blocks; `next_task` does not).
  With a declared size and without a flush, the frame is byte-identical to
  `prepare_slice` for any chunking, window and execution order; an input
  that fits in one segment takes the batch's serial fallback with or without
  a declared size. Finishing, failing or dropping the session closes the
  queue, so executor loops end; dropping every queue handle fails the stream
  with the new `ParallelEncodeError::TaskQueueClosed` or `TaskAbandoned`
  instead of hanging. Stream failures are the new `StreamFailed` with the
  cause as its source, repeated on every later call. `push`, `drain_into`,
  `finish_into`, `run_queued` and `queue()` are removed.
- `ParallelEncoderSession` and `ParallelEncoderSessionOwned` have
  `process_uninit`, which delivers into `&mut [MaybeUninit<u8>]` such as
  `Vec::spare_capacity_mut` without zeroing it first. It produces the same
  bytes, counts, statuses and errors as `process`, writes nothing past
  `produced`, and may be mixed with `process` on one stream. The AFL
  `parallel` target alternates the two.
- Parallel streams have `std::io` adapters.
  `ParallelCompressor::writer(sink, stream, window)` returns a
  `ParallelEncoderWriter` and `ParallelCompressor::reader(source, stream,
  window)` a `ParallelEncoderReader`, each beside the `ParallelTaskQueue`
  their segment tasks go to, as `start` does. Both drive the parallel session
  and produce its bytes, so with a declared size and without a flush the
  output is byte-identical to `prepare_slice` however writes or source reads
  are split. Unlike `process`, they block in `wait` while the window is full
  or a part is pending, so the queue must run on other threads. The writer
  keeps `EncoderWriter`'s transactional guarantees: nothing is lost to short
  writes or sink errors, `Write::flush` is `Operation::Flush`, and `finish`
  returns the adapter inside `FinishError` for a retry. `reader.into_parts()`
  returns read-ahead source bytes as the new `EncoderReaderParts`
  (`source`, `unread_input`), which `EncoderReader::into_parts` now returns
  too. `ParallelEncodeError` now converts into `std::io::Error`, taking the
  kind of its root cause through `StreamFailed` and `BatchFailed` and never
  `Interrupted` or `WouldBlock`. The AFL `parallel` target also drives both
  adapters.
- Batch tasks report exactly once: a task dropped unrun is
  `TaskAbandoned { segment }` and one that unwinds `TaskPanicked { segment }`
  (the panic still propagates and its engine is discarded). A failed batch
  returns the new `ParallelEncodeError::BatchFailed` with the first failing
  task's cause as its source, and `finish_into` leaves its output untouched;
  `InvalidState` now only reports a task leaked with `mem::forget`. Batch
  frames are unchanged.
- A new `parallel` Criterion bench (`benches/parallel.rs`) compresses one
  16 MiB input in 1 MiB segments on four executor threads through the batch, the session and the
  writer, beside zstd's single-threaded `ZSTD_compress2`. Measured with
  `cargo bench --bench parallel -- --warm-up-time 1
  --measurement-time 3` (Apple M5 Pro): all three write the same frame, and
  the session and writer run within noise of the batch (level 1: 9.99,
  10.08 and 10.02 ms; level 3: 17.62, 17.27 and 17.12 ms). zstd serial takes
  18.09 and 30.37 ms; the parallel frames are 0.05% and 0.36% larger
  (6286456 vs 6283433 and 5712713 vs 5692172 bytes).
- `mzstd` and `mzstd-ffi` are now dual-licensed under MIT or
  Apache-2.0, at your option. The MIT text moved from `LICENSE` to
  `LICENSE-MIT`, and `LICENSE-APACHE` was added.
- The README and crate docs have one "Choose your API" table covering
  both codecs, the `std::io` adapters and `ParallelCompressor`
  (`prepare_slice`, `start`). In the crate docs it renders for every feature
  set; APIs a build leaves out link to the feature-selection section.
- The `CI Fuzz` workflow archives AFL's findings before uploading them:
  `actions/upload-artifact` rejects AFL's file names, which contain `:`.

- Added `Backend`, a public, host-validated SIMD level
  (`fearless_simd`): `Backend::available`, `Backend::name`,
  `Display`/`Debug`, `CompressorBuilder::with_backend` /
  `DecompressorBuilder::with_backend`, and `Compressor::backend` /
  `Decompressor::backend`. The default is detected once when a codec is
  built; every backend produces identical output. `compression` and
  `decompression` now depend on `fearless_simd`, and `compression` on
  `branches` for safe prefetch hints.
- Decompression is 2.5-9x faster, now at 0.93-1.18x of zstd 1.5.7's time
  on `cargo bench --bench decompress` (i7-13700KF, AVX2, one core),
  with identical output and the same verdicts on malformed input:
  - Huffman and sequence bitstreams use a 64-bit container refilled where
    the reference refills. Four-stream literals decode interleaved with
    the reference's sentinel fast loops, with a pair (X2) table when the
    reference's timing model prefers it.
  - Sequence tables carry baselines and extra-bit counts per state;
    predefined tables are kept between blocks; tables and buffers are
    reused.
  - Sequences execute with wildcopies, including a byte-shuffle kernel for
    overlapping short-offset matches on SSSE3, AVX2, AVX-512, NEON and
    WASM SIMD.
  - `decompress_to_slice` decodes straight into the destination when every
    frame declares a content size that fits.
- Compression is 1.3-3.4x faster. On `cargo bench --bench compress` it now
  runs at 0.88-1.07x of zstd 1.5.7's time on small inputs and at levels
  16-19, 1.03-1.17x on 1 MiB of text, and 1.1-1.3x on binary input and
  in streaming. Frames stay byte-identical to zstd 1.5.7 on every backend:
  - The fast and dfast finders are specialized per minimum match length,
    read through fixed-width windows over the block's prefix, and mask
    their table indices; extDict variants work the same way.
  - The greedy, lazy, lazy2 and btlazy2 finders compare row tags with one
    `u8x16`/`u8x32`/`u8x64` compare (`ZSTD_row_getMatchMask`), prefetch
    rows 8 positions ahead as the reference does, and are specialized per
    search, depth, minimum match, row size and extDict mode.
  - The optimal parser (btopt, btultra, btultra2) and LDM are specialized
    per backend, optimization level and extDict mode; one binary-tree walk
    serves insertion and match collection; prices come from tables
    rebuilt at each rescale with a vectorized weight form.
  - Match lengths are compared a word at a time, then with native vectors.
  - Entropy coding follows the reference's BMI2 builds: packed Huffman
    codes with its two-container loop, interleaved histograms, the fast FSE
    spread, and 16-byte literal copies.
  - Per call: block states swap instead of copying, and tables are reused
    whenever indices continue, as `ZSTD_reset_matchState` does.
- XXH64 stays scalar: an AVX2 kernel measured 1.8x slower (no 64-bit
  vector multiply); the scalar code matches the reference's throughput.

## [v0.1.0](https://github.com/M-Compressors/mzstd/releases/tag/v0.1.0) - 2026-10-13

First version: a safe-Rust Zstandard encoder byte-identical to zstd 1.5.7,
an independent RFC 8878 decoder, parallel compression, and a C ABI.

### Compression

- Added `Compressor` with `compress`, `compress_into`, `compress_to_slice`
  and `compress_to_uninit`. One-shot output is byte-identical to
  `ZSTD_compress2` with the same parameters.
- Added incremental sessions: `EncoderSession`, and `EncoderSessionOwned`
  with `reinit` and `into_compressor`. A session matches
  `ZSTD_compressStream2` driven with the same chunks, output capacities and
  `Continue`/`Flush`/`End` operations, including the reference's direct
  compression of a final `End` and the content size it then records.
- Configuration in `EncoderConfig`:
  - levels -131072..=22 (`Level`), the explicit `CompressionParams` (window,
    chain, hash and search logs, minimum match, target length, `Strategy`);
  - long distance matching (`LongDistanceMatching`, `LdmParams`);
  - checksum and content-size flags, and a source size hint.
  - Out-of-range values fail with `ConfigError::OutOfRange`, which names the
    `Parameter`. `Compressor::default()` uses level 3.
- Added `std::io` adapters (`EncoderReader`, `EncoderWriter`, `FinishError`)
  and memory retention control (`RetentionPolicy`, `trim`,
  `retained_bytes`).
- The core ports zstd 1.5.7's encoder:
  - all nine strategies with their extDict variants, the row match finder
    and binary trees;
  - the optimal parser, including btultra2's first-block pass;
  - long distance matching;
  - the pre- and post-block splitters;
  - FSE and Huffman table selection;
  - streaming buffers and window wrap-around;
  - index overflow correction.

### Decompression

- Added `Decompressor` with `decompress`, `decompress_into` and
  `decompress_to_slice`; `DecoderSession` and `DecoderSessionOwned`; the
  `DecoderReader` and `DecoderWriter` adapters. Concatenated and skippable
  frames are supported.
- `DecodeLimits` bound the window (default 2^27, up to 2^31), the input and
  the output. Failures are typed (`DecodeError`, `InvalidDataKind`).
- It is stricter than the reference in two places: Huffman streams must be
  consumed exactly, and offsets beyond the window are rejected in every API.
  Frames that need a dictionary fail with `DictionaryUnsupported`.

### Parallel compression (`std`)

- Added `compressor::parallel`:
  - `ParallelCompressor`, with `prepare_slice` batches of caller-run tasks
    and streaming `ParallelEncoderSession`s with a `ParallelTaskQueue`;
  - segments that reach back into an overlap of the previous input;
  - frames independent of the task count and execution order;
  - panic-safe task completion.
- Parallel frames decode anywhere but are not byte-identical to the serial
  encoder or to zstd's multithreaded mode.

### Tooling

- Added `mzstd-ffi`: `mzstd_compress` (byte-identical to `ZSTD_compress`),
  `mzstd_decompress`, `mzstd_compress_bound`, and `include/mzstd.h`.
- Added `zstd-ffi`, a test-only crate that builds the vendored zstd v1.5.7
  and provides safe oracle wrappers and corpora.
- Added AFL++ targets in `fuzz/afl`: `differential_c`, `output_capacity`,
  `encoder_session`, `compressor_lifecycle`, `parallel`,
  `parameter_parsing`, `decompress`, `decode_streaming` and
  `decode_roundtrip`. Each has committed regressions, a seed builder over
  upstream's test data, and a campaign script.
- Added Criterion benchmarks against zstd (`compress`, `decompress`, and
  `mzstd-ffi`'s `one_shot`), CI workflows and architecture specifications.
- Measured with `cargo bench --bench compress -- 'compress/(text-1MiB|binary-1MiB)/'`
  and `cargo bench --bench decompress -- 'decompress/(text-4MiB|binary-4MiB)/level-3'`
  (`--warm-up-time 1 --measurement-time 3`, Apple M5 Pro, rustc 1.99).
  Output sizes are identical on both sides. Compression runs at 0.5–0.7×
  zstd's speed (text 1 MiB, level 3: 418 vs 775 MiB/s; level 19: 3.8 vs
  5.5 MiB/s). Decompression runs at 0.2–0.35× (text 4 MiB: 716 MiB/s vs
  2.19 GiB/s). Neither codec has SIMD yet.
