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
   is not a snapshot dependency. On the ordinary raw singleton and mirrors,
   its receipt still authorizes a generation until the Pool commits deletion. *)
Inductive clear_action := KeepMarker | ClearPrimary | DeletePoolReceipt.

Definition clear_marker selected empty marker_present pool_receipted :=
  if selected && empty && marker_present
  then if pool_receipted : bool then DeletePoolReceipt else ClearPrimary
  else KeepMarker.

Theorem no_orphan_marker_clear_before_selection empty present pool_receipted :
  clear_marker false empty present pool_receipted = KeepMarker.
Proof. reflexivity. Qed.

Theorem retained_orphan_marker_cannot_be_cleared selected present pool_receipted :
  clear_marker selected false present pool_receipted = KeepMarker.
Proof. destruct selected; reflexivity. Qed.

Theorem empty_receipted_orphan_marker_uses_pool_deletion :
  clear_marker true true true true = DeletePoolReceipt.
Proof. reflexivity. Qed.

(* Erasure stores shards, not the logical key on the primary. Exact Pool
   evidence is required after selected inode reconciliation. *)
Definition clear_erasure_orphan writable reconciled verified :=
  if writable && reconciled && verified then DeletePoolReceipt else KeepMarker.

Theorem erasure_orphan_cleanup_requires_exact_selected_authority writable reconciled verified :
  clear_erasure_orphan writable reconciled verified = DeletePoolReceipt ->
  writable = true /\ reconciled = true /\ verified = true.
Proof. destruct writable, reconciled, verified; simpl; intuition discriminate. Qed.

(* Reconciled means the selected root no longer requires orphan cleanup,
   post-replay state is clean, and no intent remains. A settled singleton
   may also delete a present marker, but only after its receipted payload
   verifies. A complete mirror retains its existing missing-primary rule. *)
Definition clear_orphan_on_reopen writable complete reconciled primary present singleton exact :=
  if writable && complete && reconciled && present && (negb primary || (singleton && exact))
  then DeletePoolReceipt else KeepMarker.

Theorem orphan_receipt_removal_requires_write_authority_and_reconciliation
    writable complete reconciled primary present singleton exact :
  clear_orphan_on_reopen writable complete reconciled primary present singleton exact = DeletePoolReceipt ->
  writable = true /\ complete = true /\ reconciled = true /\ present = true /\
  (primary = false \/ (singleton = true /\ exact = true)).
Proof. destruct writable, complete, reconciled, primary, present, singleton, exact;
  simpl; intuition discriminate. Qed.

Theorem missing_primary_does_not_strand_selected_receipt singleton exact :
  clear_orphan_on_reopen true true true false true singleton exact = DeletePoolReceipt.
Proof. reflexivity. Qed.

Theorem verified_obsolete_singleton_marker_can_be_retired :
  clear_orphan_on_reopen true true true true true true true = DeletePoolReceipt.
Proof. reflexivity. Qed.

Theorem present_unverified_marker_survives_reopen singleton :
  clear_orphan_on_reopen true true true true true singleton false = KeepMarker.
Proof. destruct singleton; reflexivity. Qed.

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
