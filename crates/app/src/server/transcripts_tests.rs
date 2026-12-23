//! Tests of the transcript reader: the lines of a file read from its end, in blocks.

use super::super::transcripts::{Backward, plain_text};
use std::time::{Duration, Instant};

/// The pieces a random transcript is made of: line breaks (also the ones that take two bytes or three), text with several-byte
/// letters, and bytes that are only the middle of a letter.
const PIECES: [&[u8]; 10] = [b"\n", b"\r", b"\r\n", b"a", "é".as_bytes(), "€".as_bytes(), &[0x80], "\u{2028}".as_bytes(), "\u{85}".as_bytes(), b"\x0b"];

/// The whole answer of a file as one block: the reading that every block size must give the same as.
fn whole(path: &std::path::Path, tail: usize) -> String {
    plain_text(&mut Backward::with(path, 1 << 40, 1 << 40).unwrap(), tail).unwrap()
}

#[test]
fn test_small_blocks_give_the_same_lines_as_one_block() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = move || {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (seed >> 33) as usize
    };
    for case in 0..300 {
        let mut bytes = Vec::new();
        for _ in 0..next() % 30 {
            bytes.extend_from_slice(PIECES[next() % PIECES.len()]);
        }
        std::fs::write(&path, &bytes).unwrap();
        for tail in [1usize, 4, 1000] {
            let expected = whole(&path, tail);
            for block in [1u64, 2, 3, 4, 5, 7, 16] {
                let got = plain_text(&mut Backward::with(&path, block, 1 << 40).unwrap(), tail).unwrap();
                assert_eq!(got, expected, "case {case}, block {block}, tail {tail}, bytes {bytes:?}");
            }
        }
    }
}

#[test]
fn test_a_run_of_two_million_newlines_is_read_in_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    let mut bytes = b"x\n".to_vec();
    bytes.resize(bytes.len() + 2_000_000, b'\n');
    std::fs::write(&path, &bytes).unwrap();
    let started = Instant::now();
    let got = plain_text(&mut Backward::open(&path).unwrap(), 200).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    assert_eq!(got, "\n".repeat(200));
}

#[test]
fn test_a_run_of_two_million_0x80_bytes_is_read_in_time() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    std::fs::write(&path, vec![0x80u8; 2_000_000]).unwrap();
    let started = Instant::now();
    let got = plain_text(&mut Backward::open(&path).unwrap(), 200).unwrap();
    assert!(started.elapsed() < Duration::from_secs(10), "took {:?}", started.elapsed());
    let shown = format!("{} … (a line of 2 MB)\n", "\u{FFFD}".repeat(2000));
    assert_eq!(got, shown);
}

#[test]
fn test_a_crlf_break_is_not_split_by_a_block_edge() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("transcript.txt");
    std::fs::write(&path, b"one\r\ntwo\r\n").unwrap();
    for block in 1..=6u64 {
        let got = plain_text(&mut Backward::with(&path, block, 1 << 40).unwrap(), 10).unwrap();
        assert_eq!(got, "one\ntwo\n", "block {block}");
    }
}
