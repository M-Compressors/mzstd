# Framing containers

Package multiple resources, metadata, and optional dictionary references in an
opt-in Zstandard container. A container is useful when an application needs
resource boundaries or indexed access in addition to compression.

## Enable framing

```toml
[dependencies]
mzstd = { version = "0.2.20", features = ["framed"] }
```

The examples use std, compression, and decompression. Framing APIs may
change in a patch release. Use `FramedDecompressor` to preserve resources and
metadata. An ordinary Zstandard decoder extracts the concatenated visible
resources. It skips the container metadata, hidden resources, directory, and footer.

| Concept | Meaning |
| --- | --- |
| Container | The enclosing structure, with resources and optional metadata/directory/footer |
| Resource | One logical payload, compressed or stored verbatim |
| Chunk | A bounded portion of a resource on the wire. Each visible compressed chunk is a standard Zstandard frame |
| Directory | Optional index used to seek to selected resources |

The library's parallel compressor emits **one raw Zstandard stream**. It does not
emit framing containers. To compress one input across cores, see
[parallel compression](parallel.md).

## One container, two resources

Use borrowed inputs when all resource bytes are available. In this example, the
first resource is Zstandard-compressed. The second is explicitly stored without
compression.

```rust
use mzstd::framing::{
    FramedCompressor, FramedDecompressor, FramedEncodeConfig, FramedInput, FramedItem,
    FramedResource, ResourceEncoding,
};
use mzstd::{EncoderConfig, Level};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let text = b"a document with repeated content\n".repeat(1000);
    let binary = [0x91, 0x02, 0x7f, 0x00];
    let mut stored = FramedResource::from(binary.as_slice());
    stored.encoding = ResourceEncoding::Uncompressed;
    let items = [
        FramedItem::Resource(FramedResource::from(text.as_slice())),
        FramedItem::Resource(stored),
    ];

    let config = FramedEncodeConfig::default()
        .with_encoder_config(EncoderConfig::default().with_level(Level::try_from(3)?));
    let mut encoder = FramedCompressor::new(config)?;
    let container = encoder.compress(FramedInput::from(items.as_slice()))?;

    let mut decoder = FramedDecompressor::new(Default::default())?;
    let decoded = decoder.decompress(&container)?;
    assert_eq!(decoded.resources.len(), 2);
    assert_eq!(decoded.resources[0].data, text);
    assert_eq!(decoded.resources[1].data, binary);
    Ok(())
}
```

`compress_into` appends a container to a reusable Vec. `compress_to_slice`
writes into caller storage. You can reuse the owner for later containers.
The [framed compressor specification](../architecture/framing.md) describes
size contracts, retention, and native incremental output APIs.

## Write resources and metadata

Use a writer when resource input arrives gradually. Write resource metadata before
the resource that it describes. Finish each resource before you start the next one.
Then finish the container.

```rust
use mzstd::framing::{
    FramedCompressor, FramedDecompressor, FramedEncodeConfig, FramingConfig, MetadataField,
    MetadataKind,
};
use mzstd::{EncoderConfig, Level};
use std::io::Write;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let config = FramedEncodeConfig::default()
        .with_encoder_config(EncoderConfig::default().with_level(Level::try_from(3)?))
        .with_framing_config(FramingConfig {
            chunk_bytes: 4096,
            ..Default::default()
        });
    let mut encoder = FramedCompressor::new(config)?;
    let mut writer = encoder.framed_writer(Vec::new(), Default::default())?;
    writer.metadata(
        MetadataKind::Resource,
        &[MetadataField {
            code: *b"id",
            value: b"notes.txt",
        }],
    )?;
    {
        let mut resource = writer.resource(Default::default(), Default::default())?;
        resource.write_all(b"first part\n")?;
        resource.write_all(b"second part\n")?;
        resource.try_finish()?;
    }
    {
        let mut resource = writer.uncompressed_resource(Default::default())?;
        resource.write_all(&[1, 2, 3, 4])?;
        resource.try_finish()?;
    }
    let container = writer.finish().map_err(|failure| failure.error)?;

    let mut decoder = FramedDecompressor::new(Default::default())?;
    let decoded = decoder.decompress(&container)?;
    assert_eq!(decoded.resources[0].data, b"first part\nsecond part\n");
    assert_eq!(
        decoded.resources[0]
            .metadata
            .as_ref()
            .and_then(|m| m.name()),
        Some("notes.txt")
    );
    assert_eq!(decoded.resources[1].data, [1, 2, 3, 4]);
    Ok(())
}
```

Neither resource drop nor container drop performs I/O. If you drop an unfinished
resource, you abandon its container.

`try_finish` lets you retry resource finalization. Container `finish` consumes the
writer. If it fails, `FramingFinishError` retains the writer for recovery through
its `writer` and `error` fields. The in-memory example above keeps the error and
discards the writer. See the
[retry state machine](../architecture/framing.md#state-cancellation-and-retry).

Metadata `id` is a caller-provided UTF-8 name, not an extraction path or a
unique lookup key. The caller supplies the checksums. The writer does not
compute them and the decoder does not verify them.

## Indexed resource reads

Indexed reads need a container with a central directory on a `Read + Seek` source.
Open the footer and directory, then read a selected resource. You can use a `File`
in place of the in-memory `Cursor` below.

```rust
use mzstd::framing::{
    FramedCompressor, FramedDecompressor, FramedInput, FramedItem, FramedResource, ResourceIndex,
};
use std::io::{Cursor, Read};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let items = [
        FramedItem::Resource(FramedResource::from(b"first".as_slice())),
        FramedItem::Resource(FramedResource::from(b"second".as_slice())),
    ];
    let mut encoder = FramedCompressor::new(Default::default())?;
    let container = encoder.compress(FramedInput::from(items.as_slice()))?;

    let mut decoder = FramedDecompressor::new(Default::default())?;
    let mut reader = decoder.framed_seek_reader(Cursor::new(container))?;
    assert_eq!(reader.resources().len(), 2);
    let mut selected = Vec::new();
    reader
        .resource(ResourceIndex(1))?
        .read_to_end(&mut selected)?;
    assert_eq!(selected, b"second");
    Ok(())
}
```

A zero-based `ResourceIndex` identifies each resource, independent of metadata
names. If a resource references earlier dictionary content, the decoder can also
have to decode its dependencies. A selected resource reader implements `Read`. The
enclosing reader uses `Seek` to locate container content.

The final frame is a seek table in zstd’s `contrib/seekable_format` layout.
See [indexed decoder mechanics](../architecture/framed-decoder.md).

## Limits and streaming decoding

`FramingConfig` bounds encoder chunks, metadata, resource/chunk counts, and
framing storage. `FramedDecodeConfig` / `FramedDecodeLimits` control decoder
budgets. Raw `DecoderConfig` limits apply within compressed resources.
Choose limits for the workload before you decode untrusted containers.

For input that arrives in pieces, `FramedDecompressor::start` exposes incremental
events. `framed_reader` adapts a `BufRead` source. The default input mode is
`FramedOnly`. `InputMode::Auto` also accepts ordinary Zstandard frames. External
dictionaries need a caller-supplied resolver. See
[decoder APIs, limits, and events](../architecture/framed-decoder.md) and
[dictionaries](dictionaries.md#framing-containers).
