// SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note
use tidefs_guest_queue::with_queue;

#[test]
fn same_head_needs_a_fresh_admission_before_and_after_stop() {
    with_queue(1, |mut q| {
        let mut effects = Vec::new();
        assert!(q.admit(0).is_none());
        assert!(q.bind());
        assert!(q.admit(1).is_none());
        let first = q.admit(0).unwrap();
        assert!(q.admit(0).is_none());
        assert!(q.finish(first));
        let second = q.admit(0).unwrap();
        assert_eq!(q.with_access(first, || effects.push(1)), None);
        assert!(!q.finish(first));
        assert!(q.stop());
        assert!(!q.acknowledge_stop());
        assert!(!q.bind());
        assert_eq!(q.with_access(second, || effects.push(2)), Some(()));
        assert!(q.finish(second));
        assert!(!q.finish(second));
        assert!(q.admit(0).is_none());
        assert!(q.acknowledge_stop());
        assert!(q.bind());
        let rebound = q.admit(0).unwrap();
        assert_eq!(q.with_access(first, || effects.push(3)), None);
        assert_eq!(q.with_access(second, || effects.push(4)), None);
        assert!(!q.finish(first));
        assert_eq!(q.with_access(rebound, || effects.push(5)), Some(()));
        assert!(q.finish(rebound));
        assert!(q.stop());
        assert!(q.acknowledge_stop());
        assert_eq!(effects, [2, 5]);
    });
}
