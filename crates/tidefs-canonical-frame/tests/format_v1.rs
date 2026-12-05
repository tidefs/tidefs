// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_canonical_frame::{
    encode_into, verify, DatasetId, FrameError, FrameKey, FrameRef, Kind, ObjectId, FRAME_BYTES,
    HEADER_BYTES, MAX_PAYLOAD,
};

fn key() -> FrameKey {
    FrameKey {
        kind: Kind::Data,
        object: ObjectId(core::array::from_fn(|i| i as u8)),
        version: 0x1122_3344_5566_7788,
        ordinal: 0x0102_0304_0506_0708,
        dataset: DatasetId(core::array::from_fn(|i| 0x20 + i as u8)),
    }
}

// Independently packed LE header + 00 81 ff + zero fill to 4096 bytes;
// digest from BLAKE3 1.5.5 reference_impl, not the crate under test.
const VECTOR_DIGEST: [u8; 32] = [
    0xa5, 0x19, 0x1f, 0x86, 0x7c, 0x6e, 0xcd, 0x16, 0x6d, 0x30, 0xdc, 0xcb, 0x51, 0xca, 0x54, 0x94,
    0x8d, 0x5b, 0xb5, 0x1f, 0xd6, 0x1b, 0x11, 0x3f, 0x1b, 0x1c, 0xfa, 0xe2, 0x0d, 0x54, 0x1e, 0x77,
];

#[test]
fn independent_frame_vector() {
    let mut image = [0xaa; FRAME_BYTES];
    let payload = [0, 0x81, 0xff];
    let expected = FrameRef {
        key: key(),
        payload_len: 3,
        digest: VECTOR_DIGEST,
    };
    assert_eq!(encode_into(key(), &payload, &mut image), Ok(expected));
    assert_eq!(verify(&expected, &image), Ok(&payload[..]));
}

#[test]
fn misdirected_frame_or_damaged_payload_never_returns_bytes() {
    let mut image = [0; FRAME_BYTES];
    let expected = encode_into(key(), b"ledger", &mut image).unwrap();
    let other = FrameRef {
        key: FrameKey {
            dataset: DatasetId([0; 16]),
            ..key()
        },
        ..expected
    };
    assert_eq!(verify(&other, &image), Err(FrameError::HeaderMismatch));
    for pos in [0, 8, 10, 12, 16, 32, 40, 48, 63] {
        image[pos] ^= 0x80;
        assert_eq!(verify(&expected, &image), Err(FrameError::HeaderMismatch));
        image[pos] ^= 0x80;
    }
    image[HEADER_BYTES] ^= 1;
    assert_eq!(verify(&expected, &image), Err(FrameError::DigestMismatch));
}

#[test]
fn noncanonical_padding_is_rejected_even_with_matching_digest() {
    let mut image = [0; FRAME_BYTES];
    let mut expected = encode_into(key(), &[], &mut image).unwrap();
    assert_eq!(verify(&expected, &image), Ok(&[][..]));
    image[FRAME_BYTES - 1] = 1;
    expected.digest = *blake3::hash(&image).as_bytes();
    assert_eq!(verify(&expected, &image), Err(FrameError::NonzeroPadding));
}

#[test]
fn payload_and_medium_size_boundaries() {
    let mut image = [0; FRAME_BYTES];
    let full = [7; MAX_PAYLOAD];
    let meta = FrameKey {
        kind: Kind::Metadata,
        ..key()
    };
    let expected = encode_into(meta, &full, &mut image).unwrap();
    assert_eq!(&image[10..12], &[2, 0]);
    assert_eq!(verify(&expected, &image), Ok(&full[..]));
    assert_eq!(
        verify(&expected, &image[..FRAME_BYTES - 1]),
        Err(FrameError::WrongFrameSize)
    );
    assert_eq!(
        verify(&expected, &[0; FRAME_BYTES + 1]),
        Err(FrameError::WrongFrameSize)
    );
    assert_eq!(
        verify(
            &FrameRef {
                payload_len: u32::MAX,
                ..expected
            },
            &image
        ),
        Err(FrameError::PayloadTooLarge)
    );
    assert_eq!(
        encode_into(meta, &[9; MAX_PAYLOAD + 1], &mut image),
        Err(FrameError::PayloadTooLarge)
    );
    assert_eq!(verify(&expected, &image), Ok(&full[..]));
}
