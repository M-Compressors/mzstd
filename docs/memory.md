# Buffers and memory reuse

Every call uses two kinds of memory: the **destination** that you give to the
codec, and the **workspace** that the codec keeps for itself. You control both.

| You want to | Use |
| --- | --- |
| Get a fresh `Vec<u8>` | `compress` / `decompress` |
| Append to a Vec you already own | `compress_into` / `decompress_into` |
| Write into a fixed slice | `compress_to_slice` / `decompress_to_slice` |
| Write into uninitialized memory | `compress_to_uninit` / `decompress_to_uninit` |
| Limit what the codec keeps between calls | A [retention policy](#reusing-memory) |
| Allocate the workspace before the first frame | [`Decompressor::reserve`](#allocating-ahead) |

## Output buffers

`compress` returns a new Vec. `compress_into` appends to a supplied vector and
returns the range that contains the new frame. Existing bytes remain intact. On
failure, `compress_into` restores the original length of the vector.

`compress_to_slice` returns the number of bytes written. To allocate a
conservative buffer, use `Compressor::max_compressed_size`:

```rust
use mzstd::Compressor;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let input = b"data to compress";
    let mut encoder = Compressor::default();
    let mut output = vec![0; Compressor::max_compressed_size(input.len())?];
    let written = encoder.compress_to_slice(input, &mut output)?;
    output.truncate(written);
    assert_eq!(output, encoder.compress(input)?);
    Ok(())
}
```

If the slice is too small, the call returns an error and the slice can contain a
partial prefix. Retry the complete operation with sufficient storage.

`compress_to_uninit` and `decompress_to_uninit` accept caller-owned
`MaybeUninit<u8>` destinations. Read only the prefix that the call reports as
initialized. See
[decoder output contracts](../architecture/decoder-uninit-output.md).

## Reusing memory

To reuse workspace, keep a compressor or decompressor across requests. You manage
caller output capacity separately. A retention policy controls the storage that a
codec keeps between operations:

| Retention policy | Effect |
| --- | --- |
| `Aggressive` (default) | Keeps allocated buffers |
| `Bounded { max_bytes }` | Releases storage when retained accounting exceeds the ceiling |
| `ReleaseAll` | Releases storage after an operation |

To set the policy, use `Compressor::builder(config).with_retention(policy).build()`
or the decoder builder. For immediate cleanup, use `trim(policy)`.
`retained_bytes()` excludes caller output and allocator overhead. A retention
ceiling is not a peak memory limit.

Use a separate codec for each simultaneous independent operation. To split one
input across workers, use [parallel compression](parallel.md).

## Allocating ahead

A new decompressor allocates its workspace during its first frames. To allocate
it earlier, for example when a program starts its worker threads, call
`Decompressor::reserve` with the size of the largest block and the largest
window. The call moves this work and does not remove it, so make it before the
frames arrive:

```rust
use mzstd::{Compressor, Decompressor};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let frame = Compressor::default().compress(b"first frame")?;

    // No block is larger than 128 KiB. One-shot calls need no history.
    let mut decoder = Decompressor::default();
    decoder.reserve(128 << 10, 0)?;
    let reserved = decoder.retained_bytes();

    let mut output = [0; 11];
    decoder.decompress_to_slice(&frame, &mut output)?;
    assert_eq!(&output, b"first frame");
    assert_eq!(decoder.retained_bytes(), reserved);
    Ok(())
}
```

Frames within these sizes then decode without an allocation. Larger frames
decode too, and grow the workspace. For sessions, give the largest window: the
decoder then also allocates the history, up to twice the window and one block.
A retention policy applies to reserved storage as it does to all other storage.
