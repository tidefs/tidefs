(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One settled standalone singleton under its Pool owner. A birth count is
   the larger of the root and receipt histories. Byte pressure is separate.
   A hint does not authorize an omission, or even guarantee staging space. *)
Definition due limit lead retry epoch births (last : option (nat * nat)) :=
  (limit - lead <=? births) && (births <=? limit) &&
  match last with
  | None => true
  | Some (older, counted) => negb (epoch =? older) || (counted + retry <=? births)
  end.

Theorem due_within_scan_limit limit lead retry epoch births last :
  due limit lead retry epoch births last = true -> births <= limit.
Proof.
  unfold due. rewrite !andb_true_iff. intros [[_ H] _]. now apply Nat.leb_le.
Qed.

Theorem early_turn_before_cap limit lead retry epoch births :
  limit - lead <= births <= limit -> due limit lead retry epoch births None = true.
Proof.
  intros [L R]. unfold due. rewrite !andb_true_iff, !Nat.leb_le. tauto.
Qed.

Theorem no_same_epoch_retry_without_progress limit lead retry epoch last births :
  births < last + retry -> due limit lead retry epoch births (Some (epoch, last)) = false.
Proof.
  intro H. unfold due. rewrite Nat.eqb_refl. cbn.
  apply Nat.leb_gt in H. now rewrite H, andb_false_r.
Qed.

(* The existing scanner and planner supply complete ancestry, exact
   reachability (including the current root, retained snapshots and live
   pins), and funded predecessor-disjoint staging. They are not inferred
   from the count. The selector still owns the durable transition. *)
Definition surviving (selected : bool) (old kept : list nat) :=
  if selected then kept else old.

Theorem hint_does_not_authorize_reuse (complete funded published : bool) old kept live :
  (forall x, In x live -> In x old) ->
  (forall x, In x live -> In x kept) ->
  forall x, In x live -> In x (surviving (complete && funded && published) old kept).
Proof. unfold surviving. intros O K x L. destruct (complete && funded && published); auto. Qed.

Theorem before_selection_preserves_predecessor complete funded old kept :
  surviving (complete && funded && false) old kept = old.
Proof. now rewrite andb_false_r. Qed.

Print Assumptions due_within_scan_limit.
Print Assumptions early_turn_before_cap.
Print Assumptions no_same_epoch_retry_without_progress.
Print Assumptions hint_does_not_authorize_reuse.
Print Assumptions before_selection_preserves_predecessor.
