(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.

(* The adapter supplies a validated, geometry-projected length, or None.
   Live service and drain use the same synchronous dispatch. The blocking
   backend and user-copy calls must release their borrows before returning.
   Capacity here measures the initialized scratch length, not allocator slack. *)
Definition stage (limit capacity : nat) (projected : option nat)
  : option (nat * nat) :=
  match projected with
  | Some len => if len <=? limit then Some (len, Nat.max capacity len) else None
  | None => None
  end.

Theorem invalid_projection_does_not_stage : forall limit capacity,
  stage limit capacity None = None.
Proof. reflexivity. Qed.

Theorem oversized_transfer_does_not_stage : forall limit capacity len,
  limit < len -> stage limit capacity (Some len) = None.
Proof.
  intros limit capacity len H. unfold stage.
  apply Nat.leb_gt in H. now rewrite H.
Qed.

Theorem admitted_scratch_covers_exact_transfer : forall limit capacity len bytes kept,
  capacity <= limit -> stage limit capacity (Some len) = Some (bytes, kept) ->
  bytes = len /\ capacity <= kept /\ bytes <= kept /\ kept <= limit.
Proof.
  intros limit capacity len bytes kept Hcap H. unfold stage in H.
  destruct (len <=? limit) eqn:E; [| discriminate]. inversion H; subst.
  apply Nat.leb_le in E. repeat split; lia.
Qed.

Theorem sufficient_scratch_does_not_grow : forall limit capacity len,
  len <= capacity -> capacity <= limit ->
  stage limit capacity (Some len) = Some (len, capacity).
Proof.
  intros limit capacity len H Hcap. unfold stage.
  assert (E : (len <=? limit) = true) by (apply Nat.leb_le; lia).
  rewrite E, Nat.max_l; auto.
Qed.

(* A reported short ingress never reaches the writer. A short egress cannot
   report a completed read. Counts are assumed to describe initialized bytes. *)
Definition exact_transfer (expected copied : nat) : bool := copied =? expected.

Theorem short_copy_is_not_success : forall expected copied,
  copied < expected -> exact_transfer expected copied = false.
Proof.
  intros expected copied H. unfold exact_transfer. apply Nat.eqb_neq. lia.
Qed.

Print Assumptions invalid_projection_does_not_stage.
Print Assumptions oversized_transfer_does_not_stage.
Print Assumptions admitted_scratch_covers_exact_transfer.
Print Assumptions sufficient_scratch_does_not_grow.
Print Assumptions short_copy_is_not_success.
