// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::{scan::run, Error, BLOCK};

// Without a seekable or allocated extent, exact reads must never be attempted.
#[test]
fn invalid_or_nonadvancing_reports_are_not_evidence_of_a_hole() {
    let (a, b) = (BLOCK, 4 * BLOCK);
    for (d, h) in [
        (0, b),
        (2 * BLOCK, BLOCK),
        (a, b + 1),
        (a, a),
        (2 * BLOCK, 2 * BLOCK),
    ] {
        let out = run(
            a,
            b,
            &mut [0; 16],
            |_, _| Ok((d, h)),
            |_, _| panic!("malformed range was read"),
        );
        assert!(matches!(out, Err(Error::InvalidAllocation)), "({d}, {h})");
    }
    let limit = u64::MAX / BLOCK * BLOCK;
    assert_eq!(
        run(
            limit - BLOCK,
            limit,
            &mut [0; 1],
            |_, e| Ok((e, e)),
            |_, _| unreachable!()
        )
        .unwrap(),
        limit - BLOCK
    );
    assert_eq!(
        run(
            limit - BLOCK,
            limit,
            &mut [0; 1],
            |_, e| Ok((e - 1, e)),
            |_, b| {
                b.fill(23);
                Ok(())
            }
        )
        .unwrap(),
        limit
    );
    assert_eq!(
        run(
            b,
            b,
            &mut [0; 1],
            |_, _| unreachable!(),
            |_, _| unreachable!()
        )
        .unwrap(),
        b
    );
}

#[test]
fn an_error_after_an_earlier_hit_returns_no_watermark() {
    for fail_read in [true, false] {
        let out = run(
            0,
            3 * BLOCK,
            &mut [0; 13],
            |cur, e| {
                if cur == 0 {
                    Ok((1, 2))
                } else if fail_read {
                    Ok((e - 7, e))
                } else {
                    Err(Error::WriterFenced)
                }
            },
            |pos, b| {
                if pos == 1 {
                    b.fill(1);
                    Ok(())
                } else {
                    Err(Error::InvalidOffset)
                }
            },
        );
        assert!(matches!(
            (fail_read, out),
            (true, Err(Error::InvalidOffset)) | (false, Err(Error::WriterFenced))
        ));
    }
}

#[test]
fn exact_windows_match_dense_frontiers_on_both_sides_of_each_boundary() {
    // Unaligned data extents; all later chunks, including a partial first
    // chunk, must be examined before an earlier hit can become the result.
    let start = BLOCK;
    let end = start + 5 * BLOCK;
    let ranges = [
        (start + 7, start + BLOCK + 19),
        (start + BLOCK + 23, end - 9),
    ];
    for cap in [1u64, 31, 4096, 8191, 131072] {
        let mut positions = vec![None];
        for (lo, hi) in ranges {
            let mut stop = hi;
            while stop > lo {
                let off = lo.max(stop.saturating_sub(cap));
                // Avoid quadratic work at one-byte capacity; its mark still crosses two extents.
                if cap > 1 || off == lo || stop == hi {
                    positions.extend([Some(off), Some(stop - 1)]);
                }
                stop = off;
            }
        }
        for last in positions {
            let out = run(
                start,
                end,
                &mut vec![0; cap as usize],
                |cursor, e| {
                    Ok(ranges
                        .iter()
                        .copied()
                        .find(|&(d, _)| d >= cursor)
                        .unwrap_or((e, e)))
                },
                |offset, b| {
                    assert!(ranges
                        .iter()
                        .any(|&(lo, hi)| lo <= offset && offset + b.len() as u64 <= hi));
                    b.fill(0);
                    if let Some(ix) = last
                        .and_then(|n| n.checked_sub(offset))
                        .filter(|&n| n < b.len() as u64)
                    {
                        b[ix as usize] = 0x80;
                    }
                    Ok(())
                },
            )
            .unwrap();
            let expected = last.map_or(start, |at| (at / BLOCK + 1) * BLOCK);
            assert_eq!(out, expected, "cap {cap}, mark {last:?}");
        }
    }
}

#[test]
fn untrustworthy_seek_replies_cannot_skip_unexamined_bytes() {
    use super::extent::range;
    let (a, b) = (2 * BLOCK, 8 * BLOCK);
    // Unsupported is not EOF. A failed data query is not unsupported.
    assert_eq!(
        range(a, b, |_| Ok(None), |_| unreachable!()).unwrap(),
        (a, b)
    );
    assert_eq!(
        range(a, b, |_| Ok(Some(b + 1)), |_| unreachable!()).unwrap(),
        (b, b)
    );
    assert!(matches!(
        range(a, b, |_| Err(Error::NoSpace), |_| unreachable!()),
        Err(Error::NoSpace)
    ));
    assert!(matches!(
        range(a, b, |_| Ok(Some(a - 1)), |_| unreachable!()),
        Err(Error::InvalidAllocation)
    ));
    let d = a + 19;
    assert_eq!(
        range(
            a,
            b,
            |_| Ok(Some(d)),
            |off| {
                assert_eq!(off, d);
                Ok(None)
            }
        )
        .unwrap(),
        (d, b)
    );
    assert_eq!(
        range(a, b, |_| Ok(Some(d)), |_| Ok(Some(b + 5))).unwrap(),
        (d, b)
    );
    assert!(matches!(
        range(a, b, |_| Ok(Some(d)), |_| Ok(Some(d))),
        Err(Error::InvalidAllocation)
    ));
    assert!(matches!(
        range(a, b, |_| Ok(Some(d)), |_| Err(Error::NoSpace)),
        Err(Error::NoSpace)
    ));
}
