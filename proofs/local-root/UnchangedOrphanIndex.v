From Stdlib Require Import Bool List Arith.

(* The selected root and its reclaim order are outside this derivative write.
   [exact] means a fresh, bounded check of the current member's receipted
   payload at the live epoch. Neither a cached birth nor a read error is exact. *)
Inductive observation := Unavailable | ReadError | Verified (exact : bool) (bytes : list nat).
Inductive action := Rewrite | Refuse | Reuse.

Fixpoint same_wire (a b : list nat) :=
  match a, b with
  | nil, nil => true
  | cons x a', cons y b' => Nat.eqb x y && same_wire a' b'
  | _, _ => false
  end.

Definition plan (desired : list nat) (seen : observation) : action :=
  match seen with
  | Unavailable => Rewrite
  | ReadError => Refuse
  | Verified exact bytes =>
      if exact && same_wire desired bytes then Reuse else Rewrite
  end.

Lemma equal_wire : forall a b, same_wire a b = true -> a = b.
Proof.
  induction a as [|x a IH]; destruct b as [|y b]; cbn; try discriminate; auto.
  intros H. apply andb_true_iff in H as [Hxy Hab].
  apply Nat.eqb_eq in Hxy. apply IH in Hab. now subst.
Qed.

Theorem reuse_preserves_exact_recovery_input : forall desired seen,
  plan desired seen = Reuse -> seen = Verified true desired.
Proof.
  intros desired [| |exact bytes]; cbn; try discriminate.
  destruct exact; cbn; try discriminate.
  destruct (same_wire desired bytes) eqn:E; try discriminate.
  intros _. now apply equal_wire in E; subst.
Qed.

Theorem no_quote_or_stale_quote_keeps_the_writer : forall desired bytes,
  plan desired Unavailable = Rewrite /\ plan desired (Verified false bytes) = Rewrite.
Proof. intros; split; reflexivity. Qed.

Theorem failed_read_cannot_authorize_reuse : forall desired,
  plan desired ReadError = Refuse.
Proof. reflexivity. Qed.

Print Assumptions reuse_preserves_exact_recovery_input.
Print Assumptions no_quote_or_stale_quote_keeps_the_writer.
Print Assumptions failed_read_cannot_authorize_reuse.

(* Cleanup comes after filesystem root selection. The mutable orphan marker
   is not a snapshot dependency. Its replicated receipt still authorizes a
   current generation until the Pool commits its logical deletion. *)
Inductive clear_action := KeepMarker | ClearPrimary | DeletePoolReceipt.

Definition clear_marker selected empty marker_present mirrored :=
  if selected && empty && marker_present
  then if mirrored : bool then DeletePoolReceipt else ClearPrimary
  else KeepMarker.

Theorem no_orphan_marker_clear_before_selection empty present mirrored :
  clear_marker false empty present mirrored = KeepMarker.
Proof. reflexivity. Qed.

Theorem retained_orphan_marker_cannot_be_cleared selected present mirrored :
  clear_marker selected false present mirrored = KeepMarker.
Proof. destruct selected; reflexivity. Qed.

Theorem empty_replicated_orphan_marker_uses_receipt_deletion :
  clear_marker true true true true = DeletePoolReceipt.
Proof. reflexivity. Qed.

(* Rollback can queue the current index before publication. A queued ID is
   only a hint: the selected inode state still authorizes each removal. *)
Definition retire_queued_marker (selected queued zero_link : bool) :=
  selected && queued && negb zero_link.

Theorem queued_rollback_cannot_remove_a_predecessor_orphan selected :
  retire_queued_marker selected true true = false.
Proof. destruct selected; reflexivity. Qed.

Theorem queued_rollback_retires_an_obsolete_marker :
  retire_queued_marker true true false = true.
Proof. reflexivity. Qed.
