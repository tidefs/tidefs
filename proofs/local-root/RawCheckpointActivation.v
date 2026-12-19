(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia.
Require Import RawCheckpointWindow.

(* Each observation means a full read of the owner's exact predecessor
   bytes, not just a successful read or a decodable selector. A stale,
   unreadable, erased or short copy does not match. Staged metadata is
   already known not to overwrite anything needed by the predecessor.
   Assuming no independent media change after verification, either first
   selecting write leaves one exact predecessor copy untouched. *)
Definition may_select_span (first_matches untouched_matches : bool) :=
  andb first_matches untouched_matches.

Theorem first_span_write_preserves_untouched_witness first_matches untouched_matches :
  may_select_span first_matches untouched_matches = true -> untouched_matches = true.
Proof. destruct first_matches, untouched_matches; simpl; congruence. Qed.

Theorem span_publication_refuses_either_lost_witness first_matches untouched_matches :
  (first_matches = false \/ untouched_matches = false) ->
  may_select_span first_matches untouched_matches = false.
Proof. destruct first_matches, untouched_matches; simpl; intuition congruence. Qed.

Print Assumptions first_span_write_preserves_untouched_witness.
Print Assumptions span_publication_refuses_either_lost_witness.

(* The second sync may affect what the first copy reads back as. The
   first observation alone is not evidence of the final pair. Check the
   second, then recheck the first before handing off the write window. *)
Definition completed_span_selection first_after_second second_after_second :=
  if andb first_after_second second_after_second then BothCopies else FirstCopy.

Theorem no_span_append_after_first_successor_is_lost second_after_second :
  ~ overwrite_enabled (completed_span_selection false second_after_second).
Proof. unfold completed_span_selection, overwrite_enabled; simpl; discriminate. Qed.

Theorem successful_span_handoff_has_both_final_witnesses first second :
  overwrite_enabled (completed_span_selection first second) -> first = true /\ second = true.
Proof. destruct first, second; simpl; unfold overwrite_enabled; intuition discriminate. Qed.

Print Assumptions no_span_append_after_first_successor_is_lost.
Print Assumptions successful_span_handoff_has_both_final_witnesses.

(* A cold observation authorizes repair of the mate only. Immediately
   before repair, None means no exact witness was read, including a short
   read or I/O error. Selectors stand for exact, identity-bound bytes. The
   survivor remains outside the write set. *)
Definition repair_span_mate (survivor mate : option nat) (selected : nat) :=
  match survivor with
  | Some observed =>
      if Nat.eqb observed selected then (survivor, Some selected) else (survivor, mate)
  | None => (survivor, mate)
  end.

Theorem span_repair_without_exact_survivor_leaves_pair survivor mate selected :
  survivor <> Some selected ->
  repair_span_mate survivor mate selected = (survivor, mate).
Proof.
  destruct survivor as [observed|]; simpl; [|reflexivity].
  intros H. destruct (Nat.eqb observed selected) eqn:E; [|reflexivity].
  apply Nat.eqb_eq in E. subst. contradiction.
Qed.

Theorem span_repair_with_exact_survivor_restores_only_mate mate selected :
  repair_span_mate (Some selected) mate selected = (Some selected, Some selected).
Proof. simpl. now rewrite Nat.eqb_refl. Qed.

Print Assumptions span_repair_without_exact_survivor_leaves_pair.
Print Assumptions span_repair_with_exact_survivor_restores_only_mate.

(* The earlier exact survivor authorized only the mate write. Repair
   completion instead uses both observations after the mate's sync. *)
Definition clear_span_repair survivor_at_sync repaired_at_sync :=
  andb survivor_at_sync repaired_at_sync.

Theorem span_repair_completion_requires_both_final_witnesses survivor repaired :
  clear_span_repair survivor repaired = true <-> survivor = true /\ repaired = true.
Proof. destruct survivor, repaired; simpl; intuition discriminate. Qed.

Print Assumptions span_repair_completion_requires_both_final_witnesses.

(* Old records can intersect the selected future window. Only the inventory
   is staged early. The member writer cannot enter that window until both
   selector copies confirm selection. The new epoch makes its initial bytes
   inert even if the new selector survives before the first append. *)
Definition writes c metadata window x :=
  covers metadata x \/ (overwrite_enabled c /\ covers window x).

Theorem no_predecessor_bytes_written_while_selectable held meta window c x :
  avoids held meta -> old_possible c -> writes c meta window x ->
  ~ exists old, In old held /\ covers old x.
Proof.
  intros A O [Meta|[Both _]].
  - now apply (reserve_preserves_predecessor held meta x).
  - unfold overwrite_enabled in Both. now subst c.
Qed.

Theorem window_never_overwrites_a_retained_lifetime held meta window c x :
  avoids held meta -> avoids held window -> writes c meta window x ->
  ~ exists live, In live held /\ covers live x.
Proof.
  intros M W [Meta|[_ Window]].
  - now apply (reserve_preserves_predecessor held meta x).
  - now apply (reserve_preserves_predecessor held window x).
Qed.

Theorem a_newly_selected_uncleared_window_does_not_replay_stale_bytes
    epoch old next birth :
  old < epoch -> ~ replayable epoch next old birth.
Proof. exact (aborted_or_replaced_window_is_not_replayed epoch old next birth). Qed.

(* Restrict the native named-mount repair to a positive split witness.
   These inputs stand for the exact decoded direct predecessor pair, a
   freshly checked empty inventory and its unchanged settled Pool receipt.
   The model does not grant graph authenticity from a span selector. *)
Definition native_span_claim pair empty settled :=
  andb pair (andb empty settled).

Definition native_span_repair pair empty settled named exact_pair exact_receipts exact_stop :=
  andb (native_span_claim pair empty settled)
    (andb named (andb exact_pair (andb exact_receipts exact_stop))).

Definition native_span_append repairs first second reread :=
  andb repairs (andb (clear_span_repair first second) reread).

Theorem native_claim_without_named_authority_is_inert pair empty settled copies receipts stop :
  native_span_repair pair empty settled false copies receipts stop = false.
Proof. unfold native_span_repair; destruct (native_span_claim pair empty settled); reflexivity. Qed.

Theorem native_span_repair_requires_all_current_witnesses pair empty settled named copies receipts stop :
  native_span_repair pair empty settled named copies receipts stop = true <->
    pair = true /\ empty = true /\ settled = true /\ named = true /\
    copies = true /\ receipts = true /\ stop = true.
Proof. unfold native_span_repair, native_span_claim; repeat rewrite Bool.andb_true_iff; tauto. Qed.

Theorem native_span_no_append_on_interruption repairs first second reread :
  (first = false \/ second = false \/ reread = false) ->
  native_span_append repairs first second reread = false.
Proof. unfold native_span_append, clear_span_repair.
  destruct repairs, first, second, reread; simpl; intuition discriminate.
Qed.

Theorem native_span_failed_mate_is_retryable survivor mate selected :
  survivor = Some selected ->
  repair_span_mate survivor mate selected = (Some selected, Some selected) /\
  native_span_append true true false false = false.
Proof. intros ->; rewrite span_repair_with_exact_survivor_restores_only_mate; auto. Qed.

Print Assumptions native_claim_without_named_authority_is_inert.
Print Assumptions native_span_repair_requires_all_current_witnesses.
Print Assumptions native_span_no_append_on_interruption.
Print Assumptions native_span_failed_mate_is_retryable.
