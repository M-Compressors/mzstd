//! mzstd's decoder against zstd 1.6.0 on identical frames.
//!
//! Frames are written by the reference at several levels (and with LDM and a
//! 2^27 window for one case), checked to decode to their input through both
//! decoders, then decoded into preallocated buffers with
//! `Decompressor::decompress_to_slice` and `ZSTD_decompressDCtx`, each with a
//! reused context, and with `Decompressor::decompress_to_uninit` into a
//! buffer that is never initialized. A streaming group feeds
//! `DecoderSession` 64 KiB of input at a time, through `process` and
//! through `process_uninit`. A dictionary group decodes small records compressed with a
//! trained dictionary, each decoder holding the dictionary already parsed,
//! and a small-frame group the same records compressed without one. A
//! column group decodes one frame per column buffer, where nearly every
//! match is short and close. A first-frame group decodes one small frame
//! with a new decoder each time, with and without `Decompressor::reserve`.

use hotpath::criterion::{
    BatchSize, BenchmarkId, Config, Criterion, Throughput, criterion_group, criterion_main,
};
use mzstd::dictionary::DecodeDictionary;
use mzstd::{DecodeOperation, DecodeProgress, DecoderSession, DecoderStatus, Decompressor};
use std::hint::black_box;
use std::mem::MaybeUninit;
use zstd_ffi::corpus;
use zstd_ffi::oracle::{self, Params};

fn frames() -> Vec<(String, Vec<u8>, Vec<u8>)> {
    let text = corpus::text(4 << 20, 1);
    let binary = corpus::binary(4 << 20, 2);
    let random = corpus::random(1 << 20, 3);
    let mut out = Vec::new();
    for (name, input) in [
        ("text-4MiB", &text),
        ("binary-4MiB", &binary),
        ("random-1MiB", &random),
    ] {
        for level in [1, 3, 19] {
            let frame = oracle::compress2(input, &Params::level(level)).expect("reference");
            out.push((format!("{name}/level-{level}"), input.clone(), frame));
        }
    }
    let ldm = Params::level(9)
        .with(zstd_ffi::ZSTD_c_enableLongDistanceMatching, 1)
        .with(zstd_ffi::ZSTD_c_windowLog, 27);
    let long = [&text[..], &binary[..], &text[..]].concat();
    let frame = oracle::compress2(&long, &ldm).expect("reference");
    out.push(("text-binary-text-12MiB/ldm".to_owned(), long, frame));
    out
}

fn one_shot(c: &mut Criterion) {
    for (name, input, frame) in frames() {
        let mut ours = Decompressor::default();
        let mut theirs = oracle::Decoder::new();
        let mut output = vec![0u8; input.len()];
        assert_eq!(
            ours.decompress_to_slice(&frame, &mut output)
                .expect("decodes"),
            input.len()
        );
        assert_eq!(output, input, "{name}");
        assert_eq!(theirs.decompress_into(&frame, &mut output), input.len());
        let mut uninit = vec![MaybeUninit::<u8>::uninit(); input.len()];
        assert_eq!(
            ours.decompress_to_uninit(&frame, &mut uninit)
                .expect("decodes"),
            input.len()
        );
        println!("{name}: {} -> {} bytes", input.len(), frame.len());

        let mut group = c.benchmark_group(format!("decompress/{name}"));
        group.throughput(Throughput::Bytes(input.len() as u64));
        group.bench_function(BenchmarkId::from_parameter("mzstd"), |b| {
            b.iter(|| {
                ours.decompress_to_slice(black_box(&frame), &mut output)
                    .expect("decodes")
            });
        });
        group.bench_function(BenchmarkId::from_parameter("mzstd-uninit"), |b| {
            b.iter(|| {
                ours.decompress_to_uninit(black_box(&frame), &mut uninit)
                    .expect("decodes")
            });
        });
        group.bench_function(BenchmarkId::from_parameter("zstd"), |b| {
            b.iter(|| theirs.decompress_into(black_box(&frame), &mut output));
        });
        group.finish();
    }
}

/// Feeds `frame` to a session `chunk` bytes at a time, returning the output
/// size; `call` is one session call.
fn stream<B: ?Sized>(
    decoder: &mut Decompressor,
    frame: &[u8],
    chunk: usize,
    buffer: &mut B,
    call: fn(&mut DecoderSession<'_>, &[u8], &mut B) -> DecodeProgress,
) -> usize {
    let mut session = decoder.start();
    let mut produced = 0;
    for piece in frame.chunks(chunk) {
        let mut piece = piece;
        loop {
            let progress = call(&mut session, piece, buffer);
            piece = &piece[progress.consumed..];
            produced += progress.produced;
            match progress.status {
                DecoderStatus::Finished => return produced,
                DecoderStatus::NeedsInput if piece.is_empty() => break,
                DecoderStatus::NeedsInput | DecoderStatus::NeedsOutput => {}
            }
        }
    }
    produced
}

fn process(session: &mut DecoderSession<'_>, input: &[u8], buffer: &mut [u8]) -> DecodeProgress {
    session
        .process(input, buffer, DecodeOperation::Process)
        .expect("decodes")
}

fn process_uninit(
    session: &mut DecoderSession<'_>,
    input: &[u8],
    buffer: &mut [MaybeUninit<u8>],
) -> DecodeProgress {
    session
        .process_uninit(input, buffer, DecodeOperation::Process)
        .expect("decodes")
}

fn streaming(c: &mut Criterion) {
    let input = corpus::mixed(4 << 20, 9);
    let frame = oracle::compress2(&input, &Params::level(3)).expect("reference");
    let mut decoder = Decompressor::default();
    let mut buffer = vec![0u8; 128 << 10];
    let mut uninit = vec![MaybeUninit::<u8>::uninit(); 128 << 10];
    let chunk = 64 << 10;
    assert_eq!(
        stream(&mut decoder, &frame, chunk, &mut buffer[..], process),
        input.len()
    );
    assert_eq!(
        stream(&mut decoder, &frame, chunk, &mut uninit[..], process_uninit),
        input.len()
    );
    let mut group = c.benchmark_group("decompress-stream/mixed-4MiB");
    group.throughput(Throughput::Bytes(input.len() as u64));
    group.bench_function("mzstd", |b| {
        b.iter(|| {
            stream(
                &mut decoder,
                black_box(&frame),
                chunk,
                &mut buffer[..],
                process,
            )
        });
    });
    group.bench_function("mzstd-uninit", |b| {
        b.iter(|| {
            stream(
                &mut decoder,
                black_box(&frame),
                chunk,
                &mut uninit[..],
                process_uninit,
            )
        });
    });
    group.finish();
}

/// A thousand JSON-like records, each its own frame compressed at level 3
/// with a dictionary trained on similar records.
fn dictionary(c: &mut Criterion) {
    let training = corpus::records(2_000, 1);
    let samples: Vec<&[u8]> = training.iter().map(Vec::as_slice).collect();
    let bytes = oracle::train_dictionary(&samples, 16 << 10).expect("trains");
    let reference = oracle::Dictionary::auto(&bytes);
    let records = corpus::records(1_000, 2);
    let params = Params::level(3).with_dictionary(reference.clone());
    let frames: Vec<Vec<u8>> = records
        .iter()
        .map(|record| oracle::compress2(record, &params).expect("reference"))
        .collect();
    let total: usize = records.iter().map(Vec::len).sum();
    let compressed: usize = frames.iter().map(Vec::len).sum();
    println!("dictionary/records: {total} -> {compressed} bytes in 1000 frames");

    let dictionary = DecodeDictionary::try_from(&bytes[..]).expect("valid");
    let mut ours = Decompressor::default();
    let mut theirs = oracle::Decoder::with_dictionary(&reference).expect("loads");
    let mut output = vec![0u8; 4 << 10];
    for (record, frame) in records.iter().zip(&frames) {
        let written = ours
            .decompress_with_dictionary_to_slice(&dictionary, frame, &mut output)
            .expect("decodes");
        assert_eq!(&output[..written], &record[..]);
        assert_eq!(theirs.decompress_into(frame, &mut output), record.len());
    }
    let mut group = c.benchmark_group("decompress-dictionary/records-1000");
    group.throughput(Throughput::Bytes(total as u64));
    group.bench_function("mzstd", |b| {
        b.iter(|| {
            for frame in &frames {
                ours.decompress_with_dictionary_to_slice(
                    &dictionary,
                    black_box(frame),
                    &mut output,
                )
                .expect("decodes");
            }
        });
    });
    group.bench_function("zstd", |b| {
        b.iter(|| {
            for frame in &frames {
                theirs.decompress_into(black_box(frame), &mut output);
            }
        });
    });
    group.finish();

    // The same records without a dictionary: the per-frame cost that the
    // dictionary does not add.
    let plain: Vec<Vec<u8>> = records
        .iter()
        .map(|record| oracle::compress2(record, &Params::level(3)).expect("reference"))
        .collect();
    let mut theirs = oracle::Decoder::new();
    let mut group = c.benchmark_group("decompress-small/records-1000");
    group.throughput(Throughput::Bytes(total as u64));
    group.bench_function("mzstd", |b| {
        b.iter(|| {
            for frame in &plain {
                ours.decompress_to_slice(black_box(frame), &mut output)
                    .expect("decodes");
            }
        });
    });
    group.bench_function("zstd", |b| {
        b.iter(|| {
            for frame in &plain {
                theirs.decompress_into(black_box(frame), &mut output);
            }
        });
    });
    group.finish();
}

/// One frame per column buffer through one reused context, as a columnar
/// reader (Arrow IPC, a spill file) decodes: integers, decimals and offsets
/// whose high zero bytes give a match of 3 to 15 bytes at offset 4, 8 or 16
/// in nearly every value.
fn column_frames(c: &mut Criterion) {
    let buffers = corpus::columns(16, 4);
    let total: usize = buffers.iter().map(Vec::len).sum();
    let longest = buffers.iter().map(Vec::len).max().expect("buffers");
    let frames: Vec<Vec<u8>> = buffers
        .iter()
        .map(|buffer| oracle::compress2(buffer, &Params::level(3)).expect("reference"))
        .collect();
    let mut ours = Decompressor::default();
    let mut theirs = oracle::Decoder::new();
    let mut output = vec![0u8; longest];
    for (buffer, frame) in buffers.iter().zip(&frames) {
        let written = ours
            .decompress_to_slice(frame, &mut output)
            .expect("decodes");
        assert_eq!(output[..written], buffer[..]);
    }
    let size: usize = frames.iter().map(Vec::len).sum();
    println!("columns: {total} -> {size} bytes");

    let mut group = c.benchmark_group("decompress-frames/columns");
    group.throughput(Throughput::Bytes(total as u64));
    group.bench_function("mzstd", |b| {
        b.iter(|| {
            for frame in &frames {
                ours.decompress_to_slice(black_box(frame), &mut output)
                    .expect("decodes");
            }
        });
    });
    group.bench_function("zstd", |b| {
        b.iter(|| {
            for frame in &frames {
                theirs.decompress_into(black_box(frame), &mut output);
            }
        });
    });
    group.finish();
}

/// The first frame of a new decoder, which allocates every buffer of a
/// one-shot call, unless `Decompressor::reserve` has. The reference
/// allocates its context when it is created.
fn first_frame(c: &mut Criterion) {
    let input = corpus::binary(8 << 10, 5);
    let frame = oracle::compress2(&input, &Params::level(1)).expect("reference");
    let mut output = vec![0u8; input.len()];
    let reserved = || {
        let mut decoder = Decompressor::default();
        decoder.reserve(128 << 10, 0).expect("memory");
        decoder
    };
    let written = reserved()
        .decompress_to_slice(&frame, &mut output)
        .expect("decodes");
    assert_eq!(output[..written], input[..]);
    println!(
        "first-frame/binary-8KiB: {} -> {} bytes",
        input.len(),
        frame.len()
    );

    let mut group = c.benchmark_group("decompress-first-frame/binary-8KiB");
    group.throughput(Throughput::Bytes(input.len() as u64));
    group.bench_function("mzstd", |b| {
        b.iter_batched_ref(
            Decompressor::default,
            |decoder| {
                decoder
                    .decompress_to_slice(black_box(&frame), &mut output)
                    .expect("decodes")
            },
            BatchSize::LargeInput,
        );
    });
    group.bench_function("mzstd-reserved", |b| {
        b.iter_batched_ref(
            reserved,
            |decoder| {
                decoder
                    .decompress_to_slice(black_box(&frame), &mut output)
                    .expect("decodes")
            },
            BatchSize::LargeInput,
        );
    });
    group.bench_function("zstd", |b| {
        b.iter_batched_ref(
            oracle::Decoder::new,
            |decoder| decoder.decompress_into(black_box(&frame), &mut output),
            BatchSize::LargeInput,
        );
    });
    group.finish();
}

criterion_group! {
    name = benches;
    config = Config::default().sample_size(10);
    targets = one_shot, streaming, dictionary, column_frames, first_frame
}
criterion_main!(benches);
