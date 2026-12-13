(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require Import MixedMirrorTail.
Import ListNotations.

(* One checkpoint worker. Disjoint observed calls are measured at the
   same layer: an enclosing retirement scope is not another charged phase.
   The caller verifies event identity, pairing and single-thread ordering. *)
Record span := Span { start : nat; finish : nat }.
Fixpoint ordered (lo hi : nat) (xs : list span) : bool :=
  match xs with
  | [] => lo <=? hi
  | x :: rest => (lo <=? start x) && (start x <=? finish x) &&
                 ordered (finish x) hi rest
  end.
Definition wall cut xs := fold_right (fun x n => after cut (start x) (finish x) + n) 0 xs.

Lemma ordered_bounds xs lo hi : ordered lo hi xs = true -> lo <= hi.
Proof.
  revert lo. induction xs as [|[a b] xs IH]; intros lo H; cbn in H.
  - now apply Nat.leb_le in H.
  - repeat rewrite andb_true_iff in H. destruct H as [[A B] C].
    apply Nat.leb_le in A,B. pose proof (IH b C). lia.
Qed.

Theorem ordered_clipped_phases_fit cut xs lo hi :
  ordered lo hi xs = true -> wall cut xs <= after cut lo hi.
Proof.
  revert lo. induction xs as [|x xs IH]; intros lo H; cbn in *.
  - apply Nat.le_0_l.
  - destruct x as [a b]; cbn in *.
    repeat rewrite andb_true_iff in H. destruct H as [[A B] C].
    apply Nat.leb_le in A,B. pose proof (IH b C) as Bound.
    pose proof (ordered_bounds xs b hi C) as Ends.
    unfold after in *.
    assert (M1 : Nat.max cut lo <= Nat.max cut a) by now apply Nat.max_le_compat_l.
    assert (M2 : Nat.max cut a <= Nat.max cut b) by now apply Nat.max_le_compat_l.
    destruct (le_dec b (Nat.max cut a)) as [Z|P].
    + replace (b - Nat.max cut a) with 0 by lia.
      eapply Nat.le_trans; [exact Bound|]. apply Nat.sub_le_mono_l. lia.
    + assert (M : Nat.max cut b = b).
      { apply Nat.max_r. exact (Nat.le_trans _ _ _ (Nat.le_max_l cut a) (Nat.lt_le_incl _ _ ((proj1 (Nat.nle_gt _ _)) P))). }
      rewrite M in Bound.
      change (b - Nat.max cut a + wall cut xs <= hi - Nat.max cut lo).
      lia.
Qed.

Theorem clipped_complement_is_exact cut xs lo hi :
  ordered lo hi xs = true ->
  wall cut xs + (after cut lo hi - wall cut xs) = after cut lo hi.
Proof.
  intro H. rewrite Nat.add_comm. apply Nat.sub_add.
  exact (ordered_clipped_phases_fit cut xs lo hi H).
Qed.

Example overlapping_peer_calls_are_rejected :
  ordered 0 12 [Span 1 8; Span 5 10] = false.
Proof. reflexivity. Qed.

Print Assumptions ordered_clipped_phases_fit.
Print Assumptions clipped_complement_is_exact.
Print Assumptions overlapping_peer_calls_are_rejected.
