#![cfg(feature = "decompression")]
//! The decoder's workspace under a counting allocator: once
//! `Decompressor::reserve` has made the buffers, operations within the
//! reserved sizes allocate nothing, the first one included.

mod decoder_support;

use decoder_support::{compress, corpora, params};
use mzstd::{
    Backend, DecodeError, DecodeLimits, DecodeOperation, DecoderConfig, DecoderStatus,
    Decompressor, RetentionPolicy,
};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;

struct Allocator;
thread_local! {
    /// Allocations so far; a buffer that grows makes one more.
    static CALLS: Cell<usize> = const { Cell::new(0) };
    /// Bytes allocated and not freed.
    static LIVE: Cell<usize> = const { Cell::new(0) };
    /// How many more allocations succeed before one fails.
    static FAIL: Cell<Option<usize>> = const { Cell::new(None) };
}
// SAFETY: allocation and deallocation are forwarded unchanged to System. The
// TLS cells allocate nothing. The optional null return is a valid GlobalAlloc
// failure.
unsafe impl GlobalAlloc for Allocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let fails = FAIL.with(|left| {
            let now = left.get();
            left.set(now.and_then(|count| count.checked_sub(1)));
            now == Some(0)
        });
        if fails {
            return std::ptr::null_mut();
        }
        CALLS.with(|calls| calls.set(calls.get() + 1));
        LIVE.with(|live| live.set(live.get().wrapping_add(layout.size())));
        // SAFETY: the allocator caller supplies a valid layout.
        unsafe { System.alloc(layout) }
    }
    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        LIVE.with(|live| live.set(live.get().wrapping_sub(layout.size())));
        // SAFETY: pointer and layout belong to a live allocation that System made.
        unsafe { System.dealloc(pointer, layout) };
    }
}
#[global_allocator]
static ALLOCATOR: Allocator = Allocator;

/// The largest block of the format.
const BLOCK: usize = 128 << 10;
/// Several windows of 128 KiB.
const LONG: usize = 600_000;

/// An input and its frame.
type Case = (Vec<u8>, Vec<u8>);

/// Frames of every corpus kind that declare their size, of at most `longest`
/// bytes, the short ones first: the literal buffer of a new decoder grows.
fn declared(longest: usize) -> Vec<Case> {
    [longest / 50, longest / 10, longest / 2, longest]
        .into_iter()
        .flat_map(|len| corpora(len, 7))
        .flat_map(|(_, input)| {
            [1, 19].map(|level| (input.clone(), compress(&input, &params(level, true, true))))
        })
        .collect()
}

/// Frames of `len` bytes that do not declare their size, with this window
/// and blocks of at most `block` bytes.
fn undeclared(len: usize, window_log: i32, block: i32) -> Vec<Case> {
    let params = params(3, true, false)
        .with(zstd_ffi::ZSTD_c_windowLog, window_log)
        .with(zstd_ffi::ZSTD_c_maxBlockSize, block);
    corpora(len, 8)
        .into_iter()
        .map(|(_, input)| {
            let frame = compress(&input, &params);
            (input, frame)
        })
        .collect()
}

/// Allocations that decoding `cases` into a slice makes.
fn one_shot(decoder: &mut Decompressor, cases: &[Case]) -> usize {
    let longest = cases.iter().map(|(input, _)| input.len()).max();
    let mut output = vec![0u8; longest.expect("cases")];
    let before = CALLS.get();
    for (input, frame) in cases {
        let written = decoder
            .decompress_to_slice(frame, &mut output)
            .expect("valid");
        assert!(output[..written] == input[..]);
    }
    CALLS.get() - before
}

/// Allocations that decoding `cases` in sessions makes, with input and output
/// in small pieces.
fn sessions(decoder: &mut Decompressor, cases: &[Case]) -> usize {
    let mut output = [0u8; 5_000];
    let before = CALLS.get();
    for (input, frame) in cases {
        let mut session = decoder.start();
        let (mut read, mut written) = (0, 0);
        loop {
            let end = frame.len().min(read + 700);
            let operation = if end == frame.len() {
                DecodeOperation::Finish
            } else {
                DecodeOperation::Process
            };
            let progress = session
                .process(&frame[read..end], &mut output, operation)
                .expect("valid");
            read += progress.consumed;
            let start = written;
            written += progress.produced;
            assert!(output[..progress.produced] == input[start..written]);
            if progress.status == DecoderStatus::Finished {
                break;
            }
        }
        assert_eq!(written, input.len());
    }
    CALLS.get() - before
}

#[test]
fn a_reserved_decoder_allocates_nothing_from_its_first_frame_on() {
    // 4096 literals and more take a buffer of a fixed size.
    for longest in [1_000, 4_095, 4_096, 100_000, 3 * BLOCK] {
        let cases = declared(longest);
        for backend in Backend::available() {
            let new = || {
                Decompressor::builder(DecoderConfig::DEFAULT)
                    .with_backend(backend)
                    .build()
            };
            assert!(one_shot(&mut new(), &cases) > 0);
            let mut decoder = new();
            decoder.reserve(longest, 0).expect("memory");
            assert_eq!(one_shot(&mut decoder, &cases), 0, "{longest} {backend:?}");
        }
    }
}

#[test]
fn a_reserved_session_allocates_nothing_from_its_first_frame_on() {
    let block = BLOCK as i32;
    // The block and the window that are reserved, and frames within them.
    let tables = [
        (BLOCK, 1 << 17, undeclared(LONG, 17, block)),
        (BLOCK, 1 << 17, undeclared(LONG, 10, block)),
        (BLOCK, 1 << 17, declared(BLOCK)),
        // The room for a block follows the window, not the blocks in it.
        (1 << 10, 1 << 17, undeclared(LONG, 17, 1 << 10)),
        // A window that is larger than the content is never filled.
        (BLOCK, 100_000, undeclared(100_000, 20, block)),
        (BLOCK, 1_000, undeclared(1_000, 20, block)),
    ];
    for (row, (block, window, cases)) in tables.iter().enumerate() {
        assert!(sessions(&mut Decompressor::default(), cases) > 0);

        let mut decoder = Decompressor::default();
        decoder.reserve(*block, *window).expect("memory");
        assert_eq!(sessions(&mut decoder, cases), 0, "row {row}");
        // One-shot calls use the history where a size is not declared.
        assert_eq!(one_shot(&mut decoder, cases), 0, "row {row}");
    }
}

#[test]
fn frames_beyond_the_reserved_sizes_grow_the_buffers() {
    let mut decoder = Decompressor::default();
    decoder.reserve(1 << 10, 1 << 10).expect("memory");
    let reserved = decoder.retained_bytes();
    assert!(one_shot(&mut decoder, &declared(3 * BLOCK)) > 0);
    assert!(sessions(&mut decoder, &undeclared(LONG, 17, BLOCK as i32)) > 0);
    assert!(decoder.retained_bytes() > reserved);
}

#[test]
fn reserved_bytes_are_retained_bytes() {
    let baseline = LIVE.get();
    let mut decoder = Decompressor::default();
    decoder.reserve(BLOCK, 1 << 17).expect("memory");
    let reserved = decoder.retained_bytes();
    assert!(reserved > 2 << 17);

    // Sizes that the buffers already have room for change nothing.
    let calls = CALLS.get();
    decoder.reserve(BLOCK, 1 << 17).expect("memory");
    decoder.reserve(1, 1).expect("memory");
    assert_eq!((CALLS.get(), decoder.retained_bytes()), (calls, reserved));

    decoder.trim(RetentionPolicy::ReleaseAll);
    assert_eq!((LIVE.get(), decoder.retained_bytes()), (baseline, 0));
}

#[test]
fn a_retention_policy_still_releases_what_was_reserved() {
    let cases = declared(1_000);
    let mut decoder = Decompressor::builder(DecoderConfig::DEFAULT)
        .with_retention(RetentionPolicy::ReleaseAll)
        .build();
    decoder.reserve(BLOCK, 0).expect("memory");
    assert!(decoder.retained_bytes() > BLOCK);
    assert_eq!(one_shot(&mut decoder, &cases[..1]), 0);
    assert_eq!(decoder.retained_bytes(), 0);
}

#[test]
fn reservations_stop_at_the_largest_block_and_the_window_limit() {
    let limits = DecodeLimits::default().with_max_window_log(17);
    let config = DecoderConfig::from(limits.expect("valid"));
    let mut largest = Decompressor::new(config);
    largest.reserve(BLOCK, 1 << 17).expect("memory");
    let mut beyond = Decompressor::new(config);
    beyond.reserve(usize::MAX, u64::MAX).expect("memory");
    assert!(largest.retained_bytes() > 0);
    assert_eq!(beyond.retained_bytes(), largest.retained_bytes());
}

#[test]
fn a_failed_reservation_is_an_error_and_the_decoder_decodes_on() {
    let cases = declared(1_000);
    // The buffers with a size: literals, history and scratch.
    for succeed in 0..3 {
        let mut decoder = Decompressor::default();
        decoder.reserve(0, 0).expect("memory");
        FAIL.set(Some(succeed));
        let result = decoder.reserve(BLOCK, 1 << 17);
        FAIL.set(None);
        assert!(
            matches!(result, Err(DecodeError::AllocationFailed)),
            "{succeed}"
        );
        one_shot(&mut decoder, &cases);
        sessions(&mut decoder, &cases);
    }
}
