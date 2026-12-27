# Decompressor

The `decompression` feature enables the public `decompressor` module. This
module is a safe-Rust Zstandard (RFC 8878) decoder with one-shot, incremental
and `std::io` APIs, with or without a dictionary. Ownership is as follows:

- The public module owns configuration, decoder ownership, sessions, typed
  errors and the I/O adapters.
- `crate::dictionary` owns the public dictionary types.
- The private `decompressor::core` owns parsing and regeneration.

The decoder needs only `alloc`. The `io` adapters and the `std::io::Error`
conversion exist unless `no_std` is enabled. There is no `unsafe` code.
Compressed blocks run `fearless_simd` kernels on the `Backend` chosen when the
decoder is built. [Decoder fast paths](decoder-performance.md) describes the
fast paths.

The reference this decoder is checked against is zstd 1.6.0, vendored in
`zstd-ffi/vendor/zstd`. The format text is
[`zstd_compression_format.md`](../zstd-ffi/vendor/zstd/doc/zstd_compression_format.md).
[Decoder verification](decoder-verification.md) describes how the decoder is
verified.

## Module map

```mermaid
graph TD
    Lib[mzstd root re-exports] --> API
    subgraph public[decompressor]
        API[config / decoder / session / error]
        IO[io: DecoderReader / DecoderWriter]
    end
    IO --> API
    IO --> Finish[crate::finish_error::FinishError]
    API --> Retention[crate::RetentionPolicy]
    API --> Stream
    API --> Dict["crate::dictionary: DecodeDictionary, DictionaryRef, DictionaryId"]
    Dict --> DCore
    subgraph core[decompressor::core, private]
        Stream[stream: Stream state machine + decode_all] --> Frame[frame: FrameHeader, FrameDecoder]
        Stream --> History[history: output buffer = window]
        Frame --> DCore[dictionary: DecoderEntropy, DictView]
        Frame --> Block[block: BlockHeader, BlockDecoder]
        Block --> Literals[literals: LiteralsDecoder, Literals]
        Block --> Sequences[sequences: SequenceTables, execute]
        Literals --> Huffman[huffman: HuffmanTable, PairTable and LockstepRows, X1 and pair rounds]
        Huffman --> HufRef["huffman::reference: the reference's stream-end verdicts, TableKind"]
        Huffman --> Fse[fse: distributions, FseTable, SeqTable, weights]
        Sequences --> Fse
        Sequences --> Copy[copy: wildcopies, short-offset shuffles]
        Huffman --> Bits[bits: BitContainer, Sentinel, Parked, Reverse / Forward readers]
        Stream --> Ahead[ahead: WriteAhead and prefetch_write, next block's output prefetch]
        Huffman --> Ahead
        Sequences --> Ahead
        Fse --> Bits
        Sequences --> Bits
    end
    API --> Backend[crate::Backend: fearless_simd level]
    Frame --> Xxh[shared::xxhash::Xxh64]
    Core2[core modules] -.-> Format[shared::format wire constants]
```

The decoder shares two modules with the encoder: `shared::format` and
`shared::xxhash`. `shared::format` holds the wire constants, the length-code
extra bits, the predefined distributions and `highbit32`. Everything else is
decoder-private. Length-code baselines are derived at compile time from the
shared extra-bit tables (`sequences::baselines`).

## Public API

```mermaid
classDiagram
    class Decompressor {
        +new(DecoderConfig) Decompressor
        +builder(DecoderConfig) DecompressorBuilder
        +config() DecoderConfig
        +reconfigure(DecoderConfig)
        +retention() RetentionPolicy
        +backend() Backend
        +retained_bytes() usize
        +reserve(max_block_size, max_window_size) Result
        +trim(RetentionPolicy)
        +decompress(src) Vec~u8~
        +decompress_into(src, Vec) Range
        +decompress_to_slice(src, slice) usize
        +decompress_to_uninit(src, uninit slice) usize
        +start() DecoderSession
        +into_session() DecoderSessionOwned
        +reader(R) DecoderReader
        +writer(W) DecoderWriter
        +decompress_with_dictionary(dict, src) Vec~u8~
        +decompress_with_dictionary_into(dict, src, Vec) Range
        +decompress_with_dictionary_to_slice(dict, src, slice) usize
        +decompress_with_dictionary_to_uninit(dict, src, uninit slice) usize
        +start_with_dictionary(dict) DecoderSession
        +into_session_with_dictionary(D) DecoderSessionOwned~D~
        +reader_with_dictionary(R, dict) DecoderReader
        +writer_with_dictionary(W, dict) DecoderWriter
    }
    class DecodeDictionary {
        +new(bytes, DictionaryContent) Result
        +try_from(bytes) Result
        +id() Option~DictionaryId~
        +content_len() usize
        +retained_bytes() usize
    }
    class DictionaryRef {
        <<enum, Copy>>
        Decode(&DecodeDictionary)
    }
    class DecompressorBuilder {
        +with_retention(RetentionPolicy)
        +with_backend(Backend)
        +build() Decompressor
    }
    class DecoderConfig {
        +DEFAULT
        +with_frame_mode(FrameMode)
        +with_limits(DecodeLimits)
    }
    class DecodeLimits {
        +DEFAULT
        +UNBOUNDED_WINDOW_SIZE
        +with_max_window_log(u8) Result
        +with_unbounded_window()
        +with_max_input_bytes(Option)
        +with_max_output_bytes(Option)
        +max_window_size() u64
    }
    class FrameMode {
        <<enum>>
        Concatenated
        Single
    }
    class DecoderSession {
        +process(input, output, DecodeOperation) DecodeProgress
        +process_uninit(input, uninit output, DecodeOperation) DecodeProgress
        +flush(output)
        +finish(output)
        +is_finished() bool
        +total_in() u64
        +total_out() u64
        +frames_decoded() u64
        +window_size() Option~u64~
    }
    class DecoderSessionOwned~D = DecodeDictionary~ {
        +process / process_uninit / flush / finish
        +reinit()
        +into_decompressor() Decompressor
    }
    Decompressor --> DecoderConfig
    DecoderConfig --> FrameMode
    DecoderConfig --> DecodeLimits
    DecompressorBuilder --> Decompressor
    DecoderSession --> Decompressor : borrows
    DecoderSession --> DictionaryRef : borrows, optional
    DecoderSessionOwned --> Decompressor : owns
    DecoderSessionOwned --> DecodeDictionary : owns D, optional
    DictionaryRef --> DecodeDictionary
```

- **Construction.** `Decompressor::new`, `Default`, `From<DecoderConfig>`
  and `Decompressor::builder(config).with_retention(..).with_backend(..).build()`
  are infallible. The backend defaults to the best detected level. These
  constructors can be infallible because every configuration value is validated
  where it is built (`DecodeLimits::with_max_window_log` returns
  `DecodeConfigError`). Nothing is allocated until the first decode or
  `reserve`.
- **`DecoderConfig`** is a `Copy` value with `DEFAULT`, `Default` and
  `From<DecodeLimits>` / `From<FrameMode>`.
  - `FrameMode::Concatenated` (default) decodes every frame until the input
    ends, as `ZSTD_decompress` does. At least one frame (Zstandard or
    skippable) is required.
  - `FrameMode::Single` decodes exactly one frame, Zstandard or skippable, and
    stops. Sessions leave the rest unconsumed, and one-shot calls report
    `TrailingData`. A skippable frame ends the operation with no output. In the
    same way, `ZSTD_decompressStream` reports a frame complete (returns 0)
    after either kind. A reader of single-frame members therefore sees these
    skippable frames as members:
    - A trailing skippable frame is a complete empty member.
    - In a stream of only skippable frames, the frames are complete empty
      members.
    - A skippable frame before a Zstandard frame is its own member.
- **`DecodeLimits`** holds the window limit in bytes and optional input and
  output byte budgets over a whole operation. The default window limit is
  `2^27`, the reference's `ZSTD_WINDOWLOG_LIMIT_DEFAULT`.
  `with_max_window_log` can set a limit in `2^10..=2^31`, as the reference's
  streaming `ZSTD_d_windowLogMax` allows.
  - `with_unbounded_window` raises the limit to `UNBOUNDED_WINDOW_SIZE`
    (`0xF000_0000`, exponent 31 with mantissa 7). This is the widest window
    that `ZSTD_getFrameHeader` accepts, and so it is the reference's one-shot
    rule. `max_window_log` then reports 31.
  - `FrameDecoder::begin` compares the frame's declared window size against the
    limit in every API. An assertion checks that the sequence executor's 32-bit
    indices fit `UNBOUNDED_WINDOW_SIZE` plus the block slack.
- **One-shot.** There are four calls:
  - `decompress` returns a new vector.
  - `decompress_into` appends and returns the appended range. On error, it
    truncates the vector back.
  - `decompress_to_slice` fills a caller slice. It reports `OutputTooSmall`
    with the slice completely filled.
  - `decompress_to_uninit` does the same into `&mut [MaybeUninit<u8>]` and
    writes nothing past the result. See
    [uninitialized output](decoder-uninit-output.md).
- **Incremental.** `start()` borrows the decoder, and `into_session()` owns it.
  Both run the same `core::Stream` state machine, which is described below.
  Each has `process_uninit`, the same call into `&mut [MaybeUninit<u8>]`. A
  caller may mix `process_uninit` with `process`. `process_uninit` writes
  exactly `output[..produced]`.
- **Retention.** `RetentionPolicy` (shared with the encoder) is applied at
  these points:
  - after each one-shot operation
  - when a session's operation finishes or fails
  - when the next operation starts
  - when `DecoderSessionOwned::{reinit, into_decompressor}` runs

  `trim` applies a policy once. A release drops every buffer but keeps the
  session state, so a finished session still reports `Finished`.
- **Reservation.** `reserve(max_block_size, max_window_size)` allocates ahead
  what the first frames would allocate. Frames within the two sizes then
  decode without an allocation:
  - `BlockDecoder::reserve` allocates the three sequence tables, the Huffman
    table with its pair rows and lockstep copy, and the literal buffer for the
    largest block (at most 128 KiB). No table counts as built, so frames
    decode as they do without the call.
  - For a window above 0, `Stream::reserve` also allocates the history and the
    scratch buffer, which only the streaming decoder uses. The window is cut
    to the configured limit. `History::reserve` allocates the most that
    `prepare` asks for: `window + max(window, 128 KiB)`, one block and the
    copies' overlength.

  Larger frames grow the buffers as before. Retention applies to reserved
  buffers too.
- **I/O.** `reader(R)` and `writer(W)` (module `decompressor::io`) own one
  8 KiB buffer each. A failed `DecoderWriter::finish` returns the writer in
  the crate-wide `io::FinishError`.
- **Dictionaries.** Every entry point has a `*_with_dictionary` twin that takes
  `impl Into<DictionaryRef>`. See [Dictionaries](#dictionaries).
  `DecoderSession<'d>` keeps its single lifetime, because
  `start_with_dictionary` borrows the dictionary for `'d` too.
  `DecoderSessionOwned<D>` owns any `D: AsRef<DecodeDictionary>` (an `Arc`
  shares one). `D` defaults to `DecodeDictionary`, so `DecoderSessionOwned`
  without parameters still names the plain owned session.

## Errors

```mermaid
graph LR
    Kind[InvalidDataKind] -->|From| Err[DecodeError]
    Entropy[bits / fse / huffman / literals / sequences / block] -->|Result&lt;_, InvalidDataKind&gt;| Frame
    Frame[frame / stream] -->|DecodeError| Session
    Session[session::process] -->|DecodeFailure: error + consumed + produced| Caller
    OneShot[decompress*] -->|DecodeError| Caller
    Err -->|From| Io[std::io::Error]
    Session -->|io adapters| Io
```

- Entropy-level code returns `InvalidDataKind`, a `#[non_exhaustive]`
  enum that names the malformed structure: `Magic`, `FrameHeader`,
  `SkippableFrame`, `BlockType`, `BlockSize`, `LiteralsSection`,
  `HuffmanTable`, `HuffmanStream`, `FseTable`, `SequencesSection`,
  `SequenceStream`, `LiteralsOverrun`, `Offset`.
- The frame and stream layers return `DecodeError` (`#[non_exhaustive]`,
  `thiserror`). Its variants are:
  - `InvalidData { kind }`, with `kind` as its `source`
  - `UnexpectedEndOfInput`, `TrailingData`, `OutputTooSmall`,
    `ChecksumMismatch` and `ContentSizeMismatch`
  - `DictionaryUnsupported`: the frame names a dictionary and the operation has
    none
  - `DictionaryMismatch { expected, frame }`: the operation's dictionary
    declares another ID, or none
  - `WindowLimitExceeded`, `InputLimitExceeded`, `OutputLimitExceeded`,
    `AllocationFailed` and `InvalidState`
- `DecodeDictionary` constructors return `crate::dictionary::DictionaryError`:
  `NotZstdFormat` or `Corrupted`. The core's entropy parser reports an
  `InvalidDataKind`, which the dictionary layer maps to `Corrupted`.
- Sessions wrap errors in `DecodeFailure { error, consumed, produced }`,
  the exact progress of the failing call. `From<DecodeFailure>` recovers
  the error. Failures are terminal for the operation, but the decoder is
  reusable.
- `From<DecodeError> for std::io::Error` maps each group of errors to one kind:
  - Format errors become `InvalidData`.
  - Truncation becomes `UnexpectedEof`.
  - Contract violations become `InvalidInput`.
  - Allocation failure becomes `OutOfMemory`.
  - Limits become `Other`.

## Streaming state machine

`core::stream::Stream` is a resumable parser over arbitrary input pieces.
It collects every header in a scratch buffer before it acts on the header. It
does the same with the content of a block (at most 128 KiB) that arrives in
pieces. Thus the parsers below it never see partial data and never need to
suspend. When a block's content is all in the call's input, the block is
decoded where it lies, without that copy.

```mermaid
stateDiagram-v2
    [*] --> Magic
    Magic --> FrameHeader: 0xFD2FB528
    Magic --> SkippableSize: 0x184D2A5?
    Magic --> Finished: Finish, no input left, >= 1 frame (Concatenated)
    Magic --> Failed: other magic
    SkippableSize --> Skipping: size <= u32::MAX - 8
    Skipping --> Magic: payload skipped (Concatenated)
    Skipping --> Done: payload skipped (Single)
    FrameHeader --> BlockHeader: header parsed and within limits
    BlockHeader --> BlockContent: type and size valid
    BlockContent --> BlockHeader: block regenerated, not last
    BlockContent --> Checksum: last block, checksum flag
    BlockContent --> FrameEnd: last block, no checksum
    Checksum --> FrameEnd: XXH64 low 32 bits match
    FrameEnd --> Magic: Concatenated
    FrameEnd --> Done: Single
    Done --> Finished: output delivered
    FrameHeader --> Failed
    BlockHeader --> Failed
    BlockContent --> Failed
    Checksum --> Failed
    Finished --> [*]
```

`FrameEnd` is not a stored state. `end_frame` counts the frame and picks
`Magic` or `Done` directly.

Every `process` call first delivers pending output from the history. The call
returns `NeedsOutput` while any pending output remains. Thus a new block is
only decoded once the previous one is fully delivered. Each state then either
has enough bytes to advance or returns `NeedsInput`.

### The incremental contract

```mermaid
stateDiagram-v2
    [*] --> Active: start / into_session / reinit
    Active --> Active: Process -> NeedsInput / NeedsOutput
    Active --> Finishing: first Finish latches total_in + input.len
    Finishing --> Finishing: Finish with exactly the unconsumed suffix
    Active --> Complete: Single frame done and delivered
    Finishing --> Complete: frames complete at end of input
    Active --> Failed: format, limit or check error
    Finishing --> Failed: truncation, error, or changed suffix / Process after Finish
    Complete --> Complete: zero progress, Finished
    Failed --> Failed: InvalidState
```

- `Process` with empty input only drains output. It never ends the input.
- In `Concatenated` mode a frame boundary is `NeedsInput` until `Finish`
  confirms that the input ends there. `Finish` with the input exhausted inside
  a frame, or before any frame, is `UnexpectedEndOfInput`.
- The input budget slices each call's input to what remains of the
  budget. If the decoder then still needs input, the call fails with
  `InputLimitExceeded`. The output budget is checked after each block is
  regenerated, before any of the block is delivered.

### One call

```mermaid
sequenceDiagram
    participant C as Caller
    participant S as Stream::process
    participant H as History
    participant F as FrameDecoder
    participant B as BlockDecoder
    C->>S: input, output, operation
    S->>S: check failed / finished / Finish contract, apply input budget
    loop until NeedsInput, NeedsOutput or Finished
        S->>H: deliver pending into output
        alt output still pending
            S-->>C: NeedsOutput
        end
        S->>S: fill scratch for the current state; a block's content only if the input does not hold all of it
        alt block content complete, in the input or in the scratch
            S->>H: prepare(window, block_max): compact if past window + slack, ensure room
            S->>F: decode_block(backend, header, content, buffer, start)
            F->>B: raw / RLE / literals + sequences (SIMD dispatch)
            B-->>F: end of the block's output
            S->>H: commit(end)
            F->>F: XXH64 update, content-size check
            S->>S: output budget check
        end
    end
    S-->>C: DecodeProgress or DecodeFailure (consumed, produced)
```

### History and window

`core::history::History` is one buffer. It holds the frame's retained history,
followed by undelivered output. Past its fill mark, the buffer is kept
initialized with room for a block and the copies' 32-byte overlength. Blocks
are regenerated after the fill mark, and matches copy from the same buffer, so
history never wraps.

Compaction can occur before each block, when all output is delivered. If the
buffer is longer than `window + max(window, 128 KiB)`, it drops everything but
the last `window` bytes. Compaction therefore moves each byte at most once on
average. For the same reason, the buffer never exceeds `2 * window + 128 KiB`
(window `>= 128 KiB`): the retained window, a window of slack and one block.
A single-segment frame's window is its content size, so its history is
never compacted.

The one-shot driver is `Stream::walk`, behind `decode_all` and
`decode_to_slice`. It parses straight from the input slice, with no scratch
copies. It regenerates into the caller's vector or slice, which serves as
history. Each frame's history starts at the frame's first byte in the output,
so a `decompress_into` prefix is never referenced. `decompress_to_slice`
decodes straight into `dst` when every frame declares a content size that
fits. Otherwise, or on any error, it takes the incremental path, which
defines its results.

## Dictionaries

A dictionary is parsed once, when a `DecodeDictionary` is built
(`ZSTD_createDDict_advanced` and `ZSTD_loadEntropy_intoDDict`). Each operation
borrows it. The decoder keeps no reference to the dictionary between calls, so
`Stream::process`, `decode_all` and `decode_to_slice` take it as an
`Option<DictView>` argument on every call.

```mermaid
flowchart TD
    Bytes[bytes, DictionaryContent] --> Empty{empty?}
    Empty -->|yes| RawParts[id 0, no tables]
    Empty -->|no| Layout{dictionary::layout}
    Layout -->|Raw, or Auto without magic or under 8 bytes| RawParts
    Layout -->|Zstd requested, no magic| E1[NotZstdFormat]
    Layout -->|magic + ID| Load["DecoderEntropy::load (ZSTD_loadDEntropy): Huffman tree, OF / ML / LL FSE tables, 3 repeat offsets"]
    Load -->|malformed table, log too large, rep 0 or beyond the content after it| E2[Corrupted]
    Load --> ZParts[id, DecoderEntropy with pair rows prebuilt, header length]
    RawParts --> Parts[DecodeParts]
    ZParts --> Parts
    Parts --> Owned["DecodeDictionary: Box of bytes + DecodeParts"]
    Owned -->|DictionaryRef::view| View["DictView: content = bytes after the header, id, Option of entropy"]
```

- `parse_decode_parts(bytes, content)` (crate-private, in
  `dictionary::decode`) returns `DecodeParts { id, entropy, header_len }` and
  does not hold the bytes. `DecodeParts::view(bytes)` pairs the parts with
  whatever owns the bytes. `DecodeDictionary` is one such owner.
  `PreparedDictionary` (with `compression`) is the other, and
  `DictionaryRef::Prepared` views its bytes the same way.
- History is the content alone. For raw content, that is all the bytes. For
  the Zstandard format, it is the bytes after the magic number, ID, entropy
  tables and repeat offsets (`header_len`, the reference's
  `ZSTD_DDict::dictHeaderSize`). `DecodeParts::view` cuts the bytes there,
  and `DecodeDictionary::content_len` counts what is left.
- Since zstd 1.6.0 (#4991), `ZSTD_copyDDictParameters` starts `prefixStart` and
  `virtualStart` after the header, as `ZSTD_decompress_insertDictionary`
  already did. Thus a match that reaches into the header is
  `InvalidDataKind::Offset` (`corruption_detected` in the reference). zstd 1.5.7
  kept the header as history.
- The Huffman table's pair rows and its lockstep copy of the single rows
  are built when the dictionary is parsed (`HuffmanTable::build_shared`).
  Thus decoding reads the shared table and does not modify it
  (`HuffmanTable::decode_streams_shared`).

### Frame start

```mermaid
sequenceDiagram
    participant S as Stream / walk
    participant F as FrameDecoder::begin
    participant B as BlockDecoder::reset
    participant D as FrameDecoder::decode_block
    participant Q as SequenceTables::execute
    S->>F: header, limits, Option of DictView
    alt frame names ID f, no dictionary
        F-->>S: DictionaryUnsupported
    else frame names ID f, dictionary declares another or none
        F-->>S: DictionaryMismatch
    end
    F->>B: Option of DecoderEntropy
    B->>B: literals tree = Dictionary or Missing; LL/OF/ML slots = Dictionary or Empty
    B->>B: repeat offsets = dictionary's or 1, 4, 8
    loop each compressed block
        S->>D: content, out, history range, same DictView
        D->>D: dictionary content reachable iff frame output so far < window
        D->>Q: BlockContext: history start, window, dictionary content, entropy
        Q->>Q: Repeat / treeless modes read the dictionary's tables until the frame replaces them
        Q->>Q: offsets past the frame's output take execute_exactly, which copies from the dictionary's tail
    end
```

- **IDs** follow `ZSTD_decodeFrameHeader`. A frame without a dictionary ID
  decodes with any dictionary or without one. A frame with ID `f` needs a
  dictionary that declares `f`. Raw content declares no ID.
- **Entropy** follows `ZSTD_copyDDictParameters`. A Zstandard-format
  dictionary sets the reference's `litEntropy` and `fseEntropy`. As a result:
  - The frame's first treeless literals block and its first repeat-mode
    sequence tables use the dictionary's tables (`TreeSource::Dictionary`,
    `SlotContent::Dictionary`).
  - The frame's repeat offsets start at the dictionary's.

  A block that describes its own tables replaces the dictionary's tables for
  the rest of the frame. Raw dictionaries leave the same frame-start state as a
  frame without a dictionary.
- **History.** The dictionary's content is a separate segment before the
  frame's first byte (the reference's `extDict`). It is never copied into
  the output or the streaming history.
  - A block may reach into the content only when two conditions are true. The
    frame's output before the block is below the frame's window, and the
    executor's history starts at the frame's first byte.
  - An offset may then reach `output + dictionary length` bytes back, whatever
    the window. In the reference, `oLitEnd - virtualStart` bounds the offset in
    the same way.
  - The reference encoder references a dictionary only from blocks that end
    within one window of it (`ZSTD_checkDictValidity`). The first window
    is never compacted out of the streaming history. Thus this decoder decodes
    every frame that the reference encoder writes.
  - Past the first window, the window bounds offsets, as it does without a
    dictionary.
- **Hot loop.** The fast path's offset test is unchanged. A sequence that
  fails it calls the cold `execute_exactly`, which holds the check of the
  dictionary's reach and the two-segment copy. Frames without a
  dictionary execute the same instructions as before (see
  [decoder fast paths](decoder-performance.md#dictionaries)).

## Block regeneration

```mermaid
flowchart TD
    Header[Block header: last, type, size] -->|reserved type| E1[BlockType]
    Header -->|size > min window, 128 KiB| E2[BlockSize]
    Header --> Raw[Raw: copy content]
    Header --> Rle[RLE: repeat one byte size times]
    Header --> Compressed
    Compressed --> Lit{Literals type}
    Lit -->|Raw| Borrow[borrow from block]
    Lit -->|RLE| Fill[fill literal buffer]
    Lit -->|Compressed| Tree[read Huffman tree: direct or FSE weights] --> Streams
    Lit -->|Treeless| Prev{previous tree?} -->|no| E3[LiteralsSection]
    Prev -->|yes| Streams[decode 1 stream or 4 with jump table; see Huffman stream ends]
    Borrow --> Seq
    Fill --> Seq
    Streams --> Seq[Sequences header: count, modes]
    Seq -->|count 0| Tail[append literals; no trailing bytes allowed]
    Seq --> Tables[LL, OF, ML tables: predefined / RLE / FSE / repeat]
    Tables --> Loop[decode offset, match and literal lengths; update states]
    Loop --> Exec[append literals; check offset; copy match]
    Exec --> Loop
    Exec --> End{bitstream exactly consumed?}
    End -->|no| E4[SequenceStream]
    End -->|yes| Rest[append remaining literals; save repeat offsets]
```

Each layer relies on these invariants:

- **Bit readers.** Readers start after the end marker of the last byte. A
  zero last byte is rejected. Sequence streams are valid only when they are
  consumed exactly. Huffman streams are valid whenever the reference accepts
  them (see [Huffman stream ends](#huffman-stream-ends)).
  - `BitContainer` (Huffman and sequence streams) is refilled where the
    reference refills. Once reads pass the start, its unread-bit count wraps
    above 64, so such streams are rejected.
  - The Huffman weight decoder reads zeros past the start through the same
    container. It checks `overflowed` (`BIT_DStream_overflow`) as the
    reference's FSE decoder does.
  - Reads are at most 56 bits (the widest is a 31-bit offset).
- **FSE.** `read_distribution` accepts accuracy logs `5..=15`. It requires
  the probabilities to sum exactly to the table size, with no symbol above
  the alphabet. Callers then cap the log (LL/ML 9, OF 8, Huffman weights 6).
  - Huffman weights have one more limit. They are rejected when
    `FSE_DECOMPRESS_WKSP_SIZE_U32` of their log and symbol count exceeds the
    reference's fixed `HUF_READ_STATS_WORKSPACE_SIZE_U32`. That size fits log 6
    over symbols `0..=11`. Thus a 6-bit weight table that describes symbol 12
    or above fails, as `FSE_decompress_wksp` reports `tableLog_tooLarge`.
  - `FseTable::from_distribution` follows RFC 8878 section 4.1.1 (and
    matches Appendix A row for row). `SeqTable::fill_rows` spreads the same
    way and adds each symbol's baseline and extra-bit count from static
    alphabet rows.
  - Basic sequence modes borrow complete predefined tables built at compile
    time. Custom tables retain their private allocations. Repeat mode reuses
    the selected static, private or dictionary table.
  - Every state that a table produces indexes that table.
- **Huffman.** Weights above 12 or trees deeper than 12 bits are rejected.
  The implied last weight must complete a power of two. The number of weight-1
  symbols must be even and at least two. The lookup table is
  indexed by the next `log` bits. Codes are assigned by ascending weight,
  then symbol. Rows are replicated to a 12-bit lookup.
- **Literals.** The regenerated size is at most the block maximum. Four streams
  need at least six literals and a 6-byte jump table plus four non-empty
  streams. The Huffman table persists across blocks of one frame, with the
  decoder type (`TableKind`) for which the reference read it.
- **Sequences.** Repeat mode needs an earlier table in the frame. An RLE
  symbol must be in its alphabet. Each sequence is checked before it is
  executed:
  - The literal length is within the remaining literals.
  - The block output is within the block maximum.
  - `0 < offset <= min(window, bytes of this frame produced so far)`.

  The repeat-offset rules (including `Repeated_Offset1 - 1` for a zero literal
  length) follow the reference exactly. A zero offset is `Offset`.
- **Headers.** `FrameHeader::parse` reads the fields at the offsets that
  `header_size` fixed, through `dictionary_id_size`, `described_window_size`
  and `read_le`. `sequence_count` reads `Number_of_Sequences` before
  `read_header_on` updates the tables. These functions and
  `BlockHeader::parse` are proved against RFC 8878 in
  [formal verification](formal-verification.md). The proof includes that none
  of their indexing can panic.
- **Frames.** These rules apply to each frame:
  - The reserved descriptor bit must be clear.
  - A non-zero dictionary ID must match the operation's dictionary.
  - The window must be within the limit (single-segment frames: the content
    size).
  - The regenerated size may never exceed a declared content size and must
    equal it after the last block.
  - The checksum is the low 32 bits of XXH64 with seed 0.

## Huffman stream ends

RFC 8878 calls a Huffman stream faulty unless decoding it consumes every
bit exactly. zstd 1.5.7 and 1.6.0 (`huf_decompress.c`) do not always check that,
and this decoder accepts exactly what they accept. The details are as follows.

**Fast four-stream path.** `HUF_decompress4X{1,2}_usingDTable_internal_fast`
runs for four streams when all of these conditions are true:

- The tree is at most 11 bits deep (its table log is then
  `HUF_DECODER_FAST_TABLELOG`).
- Every stream holds at least eight bytes.
- The fourth segment is not empty.

The path's C loops read each stream as a continuation of the bytes before
it, down to the jump table. `HUF_decodeStreamX{1,2}` then finishes each stream
over a reader whose start is the jump table, and only the regenerated length is
checked. A stream may therefore stop short of its first bit. It may also read
on into the previous stream, the jump table and, past them, the wrapped
container of `BIT_lookBitsFast`.

There is one rejection after the loop (`HUF_initRemainingDStream`). It rejects
a stream whose loop position moved more than a word before the stream's own
start. That position depends on how many rounds the loop ran. Two parts of the
loop are therefore ported as they are:

- the round counts (`ip[0] - ilowest` over 7, and the outputs' room over 5 or
  10)
- the loop's exit when one position crosses another

The fast path also opens streams whose last byte is zero.

**Pair decoding.** `HUF_decodeLastSymbolX2` limits how many bits a stream's
last pair lookup consumes. The limit is the container's end. Thus a stream
whose last lookup reads past its bits still ends exactly. This applies on every
path that decodes pairs, including the general four-stream body and a
single stream.

**Decoder type.** A `Compressed_Literals_Block` reads its tree for single
symbols when it has one stream (`HUF_decompress1X1_DCtx_wksp`). For four
streams it reads the tree as `HUF_selectDecoder` chooses, from the literal
count and the section size including the tree. A dictionary's tree is read for
pairs (`ZSTD_loadDEntropy`). A `Treeless_Literals_Block` keeps the type
of the table it reuses. `HuffmanTable` records the type as a `TableKind`,
which `literals` and `dictionary` set after each read.

```mermaid
flowchart TD
    Entry[HuffmanTable::decode_streams / decode_streams_shared] --> Exact[exact decoder: SIMD fast loops, exact end checks]
    Exact -->|Ok| Done[literals]
    Exact -->|HuffmanStream| Cold["decode_as_reference (cold): huffman::reference::decode"]
    Cold --> Streams{four streams?}
    Streams -->|no| One["HUF_decompress1X{1,2}: decode, BIT_endOfDStream"]
    Streams -->|yes| Init{"HUF_DecompressFastArgs_init"}
    Init -->|section under 10 bytes, or length4 past it| Reject[HuffmanStream]
    Init -->|"table log 12, a stream under 8 bytes, or op[3] at the end"| General["HUF_decompress4X{1,2} body: per-stream readers, BIT_endOfDStream"]
    Init -->|supported| Loop["fast C loop, X1 or X2 by TableKind"]
    Loop --> Remaining{"each stream: op within its segment, ip at most a word before its start?"}
    Remaining -->|no| Reject
    Remaining -->|yes| Tail["HUF_decodeStream{X1,X2} from the jump table, no end check"]
    Tail --> Done
    One -->|ended exactly| Done
    One -->|no| Reject
    General -->|every stream ended exactly| Done
    General -->|no| Reject
```

The exact decoder stays the only hot path. Whatever the exact decoder accepts,
the reference accepts with the same literals. The reason is that an exactly
consumed stream reads only its own bits. Every reference path decodes those
bits to the same symbols, and no reference check fails on the stream.

Only a section that the exact decoder rejects reaches `huffman::reference`.
This module is a scalar port that follows the reference's control flow
statement for statement. It works over a model of `BIT_DStream_t`
(`BitStream`) and the fast loops' sentinel containers. Its verdict and
literals are final. The port builds `HUF_DEltX2` rows on demand from the
single-symbol rows (a pair when both codes fit in the table log).
`HUF_fillDTableX2` fills its rows in the same way. The port also does this for
12-bit trees, which the pair rows of the hot path do not serve.

The reference takes these paths on 64-bit little-endian hosts. On x86-64 builds
with dynamic BMI2 dispatch, it takes them only where the CPU has BMI2.
Elsewhere it uses the general body and rejects what the fast path
accepts. This decoder follows the fast path on every host, so its verdicts
do not depend on the machine.

## Compatibility with the reference decoder

Valid frames decode identically. On malformed input the verdicts match the
reference's. This includes Huffman literal streams that are not consumed
exactly (see [Huffman stream ends](#huffman-stream-ends)). There are these
deliberate exceptions:

- **Offsets beyond the window.** Offsets are limited to the window as well
  as to the frame's output, deterministically, in every API. The
  reference's one-shot decoder only checks the latter, and its streaming
  decoder depends on its buffer layout. Reference encoders never emit
  such offsets.
- **Block sizes.** Every API rejects raw and RLE blocks larger than the block
  maximum, and compressed blocks that regenerate more than that maximum. The
  reference's streaming decoder does the same. The reference's one-shot decoder
  only bounds compressed block input.
- **Empty input** is `UnexpectedEndOfInput`, but `ZSTD_decompress` returns an
  empty result.
- **Window limit.** The limit applies to one-shot calls too. The
  reference's one-shot API ignores `ZSTD_d_windowLogMax` and accepts any
  window of exponent at most 31, up to 3.75 GiB. `with_unbounded_window`
  matches that, and `mzstd-ffi`'s one-shot `mzstd_decompress` uses it. The
  default limit is exactly `2^27`, but the reference's streaming
  default is `2^27 + 1` bytes.
- **Huffman depth.** Trees of 12 bits are accepted, as by the reference,
  although RFC 8878 caps literal codes at 11 bits.
- **Dictionary reach.** A dictionary's content is reachable only from
  blocks that start while the frame's output is below its window.
  - Since zstd 1.6.0 the reference's streaming decoder applies the same rule,
    from the first block that starts once `decodedSize >= windowSize`.
    `ZSTD_checkContinuity` then cuts the external segment to what is left of
    the window, which for a contiguous history is nothing.
  - zstd 1.5.7 kept the segment until its ring buffer first wrapped.
  - The reference's one-shot decoder still lets any offset reach the content.
    Reference encoders never reference a dictionary later.
- **Dictionary acceptance** matches `ZSTD_DCtx_loadDictionary_advanced`
  exactly:
  - Empty bytes are no dictionary.
  - Raw content is never rejected.
  - Zstandard-format bytes are rejected where `ZSTD_loadDEntropy` rejects them.

  `DictionaryContent::Zstd` on bytes without the magic number is
  `NotZstdFormat`, where the reference reports `dictionary_corrupted`.

## Magicless frames and header queries

`DecoderConfig::with_format(FrameFormat::Magicless)` (`ZSTD_d_format`) selects
frames without a magic number. `State::Magic` of the streaming machine and the
one-shot `walk` then skip the magic number and the skippable-frame check. Every
frame starts at its header descriptor, and concatenated frames follow header to
header.
`decompressor::FrameHeaderInfo::parse(src, format)` ports
`ZSTD_getFrameHeader_advanced` over `FrameHeader::parse`. See
[OpenZL integration](openzl-integration.md#decoder-side).

```mermaid
stateDiagram-v2
    [*] --> Magic
    Magic --> FrameHeader: Magicless, or magic number read
    Magic --> SkippableSize: Standard, skippable magic
    SkippableSize --> Skipping
    Skipping --> Magic
    FrameHeader --> BlockHeader
```

## Known gaps

- **AArch64 Huffman verdicts.** On AArch64, zstd 1.6.0's double-symbol
  fast loop decodes the four streams evenly (`HUF_4X2_4WAY`). On x86-64,
  and in 1.5.7 everywhere, the fourth stream runs on its own schedule
  (once per round and inside the reloads). The reference port follows the
  x86-64 schedule. Its verdicts on streams that are
  not consumed exactly have not been compared with an AArch64 build of the
  reference.
- **Dictionaries.** An operation can have only one dictionary. There is no
  selection among several by frame ID (`ZSTD_d_refMultipleDDicts`).
  `DecodeDictionary` always copies its bytes (no `ZSTD_dlm_byRef`). A
  `PreparedDictionary` decodes through `DictionaryRef::Prepared`. That variant
  views the dictionary's own bytes with the `DecodeParts` that the dictionary
  parsed when it was built.
- **Speed.** Text at levels 1-3 decodes about 1.1x slower than the
  reference. See [decoder fast paths](decoder-performance.md#known-gaps).
- **Streaming copies.** A session regenerates every block in `History`
  and copies it to the caller's output. The reference does the same, with one
  exception, `ZSTD_decompressStream`'s single-pass shortcut. When all of a frame
  is in the call's input and the frame's declared size fits, the reference
  decodes the frame straight into the output. There is no such path here.
  - One measurement feeds 64 frames of 64 KiB, 64 KiB at a time, into a 128 KiB
    buffer (i9-13900K, 2026-12-15). The reference takes 3725 us and a session
    takes 3823 us. A trial of such a path took 3802 us.
  - On a thousand 120-byte frames, the trial took 1214 us where a session takes
    1220 us (reference: 1224 us).
  - A session goes on to the next frame within one call. Thus only a frame that
    still finds room in the output can take the path. The copy that the path
    saves is small next to the decoding. The path was not kept.
- **Memory.** The streaming history can reach twice the window plus
  128 KiB, where the reference keeps about one window plus two blocks. A
  ring buffer would close the gap. Allocation follows the output actually
  regenerated. `decompress`/`decompress_into` reserve a declared size up
  front only up to 32 bytes per unread input byte, and grow with the output
  beyond that ([output paths](decoder-performance.md#output-paths)).
- **Uninitialized output** has no `decompress_into` variant. The
  one-shot path zeroes the output of compressed blocks before it decodes into
  that output. It zeroes 4 KiB at a time, just ahead of the sequence loop
  ([uninitialized output](decoder-uninit-output.md#known-gaps)).
  `decompress` zeroes only the room of sequences shorter than 1 KiB. There is
  no exact-size output contract, unlike mbrotli.
- **Legacy formats** (zstd v0.x) are not decoded.
