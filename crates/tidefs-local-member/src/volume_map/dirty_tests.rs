// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use super::*;

const ID: DatasetId = DatasetId([4; 16]);
fn reference(k: FrameKey, body: &[u8], slot: u64) -> FramePlacement {
    FramePlacement {
        identity: MemberIdentity {
            pool: [7; 16],
            member: [8; 16],
        },
        offset: LABEL_AREA_BYTES + slot * BLOCK,
        allocation_generation: NonZeroU64::MIN,
        frame: crate::encode_into(k, body, &mut [0; crate::FRAME_BYTES]).unwrap(),
    }
}

// Derive the canonical nodes from every final ordinal. Unlike the planner, this
// oracle uses neither the dirty paths nor the previous tree height to find them.
fn rebuild(
    v: &mut Volume,
    dirty: &RangeInclusive<u64>,
    g: NonZeroU64,
    mut stage: impl FnMut(FrameKey, &[u8]) -> FramePlacement,
) {
    let mut pages = Pages::new();
    let root = if v.chunks.len() <= Tree::Volume.limit() {
        encode_leaf(&v.chunks).unwrap()
    } else {
        let top = Node::for_tip(*v.chunks.last_key_value().unwrap().0);
        for h in 0..top.level {
            let occupied: BTreeSet<_> = v.chunks.keys().map(|&q| Node::containing(h, q)).collect();
            for n in occupied {
                let intersects = n.base <= *dirty.end() && n.end() > *dirty.start();
                let r = match v.pages.get(&n) {
                    Some(&p) if !intersects => p,
                    _ => {
                        let body = if h == 0 {
                            encode_leaf(v.chunks.range(n.base..n.end())).unwrap()
                        } else {
                            encode_index(n, &pages).unwrap()
                        };
                        stage(n.page_key(ID, g), &body)
                    }
                };
                pages.insert(n, r);
            }
        }
        encode_index(top, &pages).unwrap()
    };
    v.pages = pages;
    v.manifest = stage(key(ID, Kind::Metadata, 0, g), &root);
}
#[test]
fn dirty_paths_stage_the_same_bytes_and_reserve_the_same_slots_as_a_full_rebuild() {
    let mut v = Volume {
        capacity: 1 << 40,
        manifest: reference(key(ID, Kind::Metadata, 0, NonZeroU64::MIN), &[], 0),
        chunks: BTreeMap::new(),
        pages: Pages::new(),
    };
    // Promote, grow through missing levels, cross a leaf, prune a far subtree,
    // shrink through several heights, collapse to inline and promote again.
    let mut edits = vec![
        (0, 32, true),
        (32, 30, true),
        (1 << 25, 1, true),
        (31, 4, true),
        (1 << 15, 2, true),
        (1 << 25, 1, false),
        (1 << 15, 2, false),
        (16, 25, false),
        (1000, 30, true),
        (992, 31, false),
    ];
    let mut state = 1907u64;
    for _ in 0..144 {
        state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
        let q = (state >> 20) % 1536;
        edits.push((q, 1 + (state >> 48) % 33, state & 2 == 0));
    }
    for (i, (first, len, insert)) in edits.into_iter().enumerate() {
        let g = NonZeroU64::new(i as u64 + 2).unwrap();
        let dirty = first..=first + len - 1;
        let mut added = Vec::new();
        for q in dirty.clone() {
            v.chunks.remove(&q);
            if insert {
                added.push(q);
            }
        }
        let plan = MapEdit::plan(&v, added.iter().copied(), std::slice::from_ref(&dirty));
        let reserved = plan.frames();
        for q in added {
            v.chunks
                .insert(q, reference(key(ID, Kind::Data, q, g), &q.to_le_bytes(), q));
        }
        let mut oracle = v.clone();
        let mut expected = Vec::new();
        rebuild(&mut oracle, &dirty, g, |k, body| {
            expected.push((k, body.to_vec()));
            reference(k, body, expected.len() as u64)
        });
        let mut staged = Vec::new();
        plan.persist(&mut v, ID, g, |k, body| {
            staged.push((k, body.to_vec()));
            Ok(reference(k, body, staged.len() as u64))
        })
        .unwrap();
        assert_eq!(reserved, expected.len(), "reservation at edit {i}");
        assert_eq!(staged, expected, "staged bytes at edit {i}");
        assert!(v.pages == oracle.pages, "carried placements at edit {i}");
        assert_eq!(v.manifest, oracle.manifest, "root at edit {i}");
    }
}
