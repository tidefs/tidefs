(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Linux block parent. Sysfs identity, checked byte offsets, and sorting
   are supplied by the adapter. This is not a hardware independence proof. *)
Record span := Span { start_at : nat; end_at : nat }.

Inductive checked_chain : list span -> Prop :=
| Empty : checked_chain []
| One a : start_at a < end_at a -> checked_chain [a]
| More a b rest :
    start_at a < end_at a -> end_at a <= start_at b ->
    checked_chain (b :: rest) -> checked_chain (a :: b :: rest).

Theorem adjacent_checks_keep_the_head_disjoint a rest :
  checked_chain (a :: rest) -> Forall (fun b => end_at a <= start_at b) rest.
Proof.
  remember (a :: rest) as rows eqn:Rows. intro Pass. revert a rest Rows.
  induction Pass; intros head tail Rows; inversion Rows; subst.
  - constructor.
  - constructor; [assumption|].
    apply Forall_forall. intros x In_tail.
    pose proof (IHPass b rest eq_refl) as Later.
    apply Forall_forall with (x := x) in Later; [|exact In_tail].
    inversion Pass; subst; lia.
Qed.

Definition may_initialize a b := end_at a <=? start_at b.

Theorem overlapping_adjacent_ranges_refuse_writes a b :
  start_at b < end_at a -> may_initialize a b = false.
Proof. apply Nat.leb_gt. Qed.

Example a_whole_disk_and_its_partition_refuse :
  may_initialize (Span 0 400) (Span 10 100) = false.
Proof. reflexivity. Qed.

Example adjacent_partitions_are_disjoint :
  may_initialize (Span 10 100) (Span 100 200) = true.
Proof. reflexivity. Qed.
