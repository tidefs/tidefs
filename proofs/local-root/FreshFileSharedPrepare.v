(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia List.
Require ReceiptCeiling ReceiptedCheckpoint.
Import ListNotations.

(* Exact identities are tokens here, not truncated hashes. The adapter
   supplies the admitted file and dirty cut; the Pool supplies the owner,
   selected root, append authority and observed receipt ceiling. *)
Record frontier := {
  owner : nat;
  selected_root : nat;
  dirty_cut : nat;
  append_authority : nat;
  next_generation : nat;
  receipt_ceiling : nat;
}.

Definition same_frontier quoted live :=
  (owner quoted =? owner live) && (selected_root quoted =? selected_root live) &&
  (dirty_cut quoted =? dirty_cut live) &&
  (append_authority quoted =? append_authority live) &&
  (next_generation quoted =? next_generation live) &&
  (receipt_ceiling quoted =? receipt_ceiling live).

(* Fresh-only: keys are distinct and vacant, and the certified physical
   order is leaves, manifest, other dependencies, canonical root. The
   immutable body identity includes the key and exact encoded bytes. *)
Fixpoint numbered first (bodies : list nat) : list (nat * nat) :=
  match bodies with
  | [] => []
  | body :: rest => (body, first) :: numbered (S first) rest
  end.

Record draft := {
  quoted : frontier;
  leaves : list nat;
  manifest : nat;
  metadata : list nat;
  canonical_root : nat;
}.

Definition dependencies d := leaves d ++ manifest d :: metadata d.
Definition quoted_receipts d := numbered (next_generation (quoted d)) (dependencies d).
Definition expected_prefix d := quoted_receipts d ++
  [(canonical_root d, next_generation (quoted d) + length (dependencies d))].

Fixpoint same_receipts (expected readback : list (nat * nat)) :=
  match expected, readback with
  | [], [] => true
  | (body, generation) :: rest, (seen, birth) :: tail =>
      (body =? seen) && (generation =? birth) && same_receipts rest tail
  | _, _ => false
  end.

Lemma equal_receipts expected readback :
  same_receipts expected readback = true -> readback = expected.
Proof.
  revert readback. induction expected as [|[body generation] rest IH];
    intros [|[seen birth] tail] Match; simpl in *; try discriminate; auto.
  repeat rewrite andb_true_iff in Match. destruct Match as [[Body Birth] Tail].
  apply Nat.eqb_eq in Body, Birth. now rewrite Body, Birth, (IH _ Tail).
Qed.

(* The framed-byte price includes every dependency, canonical root and
   their receipts. Pool admission also covers the tail, verification and
   selector work without spending protected Data or recovery credit. *)
Definition eligible d live observed fits_credit fresh_and_eligible framed cap :=
  same_frontier (quoted d) live && fresh_and_eligible && fits_credit &&
  (framed <=? cap) &&
  ReceiptCeiling.shared_prepare observed (receipt_ceiling live)
    (next_generation live) (length (dependencies d)).

Lemma admitted_next_generation d live observed credit fresh framed cap :
  eligible d live observed credit fresh framed cap = true ->
  next_generation (quoted d) = next_generation live.
Proof.
  unfold eligible, same_frontier. repeat rewrite andb_true_iff.
  intros E. apply Nat.eqb_eq. tauto.
Qed.

Lemma numbering_at_index bodies first i body :
  nth_error bodies i = Some body ->
  nth_error (numbered first bodies) i = Some (body, first + i).
Proof.
  revert first i. induction bodies as [|head rest IH]; intros first [|i] Found;
    simpl in *; try discriminate.
  - inversion Found. now rewrite Nat.add_0_r.
  - rewrite (IH (S first) i Found). f_equal. f_equal. lia.
Qed.

Theorem admitted_leaves_use_exact_live_generations d live observed credit fresh framed cap i body :
  eligible d live observed credit fresh framed cap = true ->
  nth_error (leaves d) i = Some body ->
  nth_error (quoted_receipts d) i = Some (body, next_generation live + i).
Proof.
  intros E Leaf. unfold quoted_receipts.
  rewrite (admitted_next_generation _ _ _ _ _ _ _ E).
  apply numbering_at_index. unfold dependencies.
  rewrite nth_error_app1; [exact Leaf|].
  apply nth_error_Some. now rewrite Leaf.
Qed.

Theorem manifest_generation_follows_all_leaves d :
  nth_error (quoted_receipts d) (length (leaves d)) =
  Some (manifest d, next_generation (quoted d) + length (leaves d)).
Proof.
  apply numbering_at_index. unfold dependencies.
  rewrite nth_error_app2, Nat.sub_diag; [reflexivity|lia].
Qed.

Theorem same_root_generation_spend_refuses d live observed credit fresh framed cap :
  selected_root (quoted d) = selected_root live ->
  next_generation (quoted d) <> next_generation live ->
  eligible d live observed credit fresh framed cap = false.
Proof.
  intros _ Different. apply Nat.eqb_neq in Different.
  unfold eligible, same_frontier. rewrite Different. now repeat rewrite andb_false_r.
Qed.

Theorem admitted_canonical_receipt_fits d live observed credit fresh framed cap :
  eligible d live observed credit fresh framed cap = true ->
  0 < next_generation live + length (dependencies d) <= receipt_ceiling live.
Proof.
  intros E. unfold eligible in E. apply andb_true_iff in E as [_ Shared].
  unfold ReceiptCeiling.shared_prepare in Shared. destruct observed; [|discriminate].
  apply andb_true_iff in Shared as [Ceiling Stage]. apply Nat.eqb_eq in Ceiling.
  subst n. eapply ReceiptCeiling.allocated_batch_fits; [exact Stage|lia].
Qed.

Theorem one_byte_over_cap_refuses d live observed credit fresh cap :
  eligible d live observed credit fresh (S cap) cap = false.
Proof.
  assert (TooLarge : (S cap <=? cap) = false) by (apply Nat.leb_gt; lia).
  unfold eligible. rewrite TooLarge, andb_false_r. reflexivity.
Qed.

Theorem exact_cap_can_admit d cap :
  0 < next_generation (quoted d) ->
  next_generation (quoted d) + length (dependencies d) <= receipt_ceiling (quoted d) ->
  eligible d (quoted d) (Some (receipt_ceiling (quoted d))) true true cap cap = true.
Proof.
  intros First Fits. unfold eligible, same_frontier, ReceiptCeiling.shared_prepare.
  repeat rewrite Nat.eqb_refl. rewrite Nat.leb_refl. simpl.
  apply (ReceiptCeiling.shared_prepare_fits_existing_ceiling
    (receipt_ceiling (quoted d)) (next_generation (quoted d))
    (length (dependencies d)) (length (dependencies d))); lia.
Qed.

(* A stale or oversized try may run ordinary preflush only while the Pool
   can vouch that nothing started and the accepted overlay is unchanged.
   Mark PossibleWrite before the first operation that can change media.
   Late admission failure cannot reset the state to Untouched. *)
Inductive attempt := Untouched | PossibleWrite | PrefixVerified | Fenced.
Inductive quote_result := Eligible | CleanDecline | Refusal.
Inductive route := UseOrdinaryPreflush | Issue | WaitForSelection | RefuseSync.

(* A preflight I/O error, a fence, or any other uncertain check is not a
   clean decline. The Pool classifies this outcome; errno is insufficient. *)
Definition quote_status (preflight_clean in_bounds : bool) :=
  if preflight_clean then
    if in_bounds then Eligible else CleanDecline
  else Refusal.

Definition admission state (overlay_unchanged : bool) quote :=
  match state with
  | Untouched => if overlay_unchanged then
                   match quote with
                   | Eligible => Issue
                   | CleanDecline => UseOrdinaryPreflush
                   | Refusal => RefuseSync
                   end
                 else RefuseSync
  | PossibleWrite | Fenced => RefuseSync
  | PrefixVerified => WaitForSelection
  end.

Definition verify_prefix state d observed p :=
  match state with
  | PossibleWrite =>
      if same_receipts (expected_prefix d) observed && ReceiptedCheckpoint.may_select p
      then PrefixVerified else Fenced
  | other => other
  end.

Theorem only_untouched_overlay_can_fall_back state overlay quote :
  admission state overlay quote = UseOrdinaryPreflush ->
  state = Untouched /\ overlay = true /\ quote = CleanDecline.
Proof. destruct state, overlay, quote; simpl; intuition discriminate. Qed.

Theorem adapter_does_not_issue_a_stale_quote d live observed credit fresh framed cap
    state overlay clean :
  next_generation (quoted d) <> next_generation live ->
  admission state overlay (quote_status clean (eligible d live observed credit fresh framed cap))
    <> Issue.
Proof.
  intros Different. destruct (eligible d live observed credit fresh framed cap) eqn:E.
  - exfalso. apply Different. eapply admitted_next_generation. exact E.
  - destruct state, overlay, clean; discriminate.
Qed.

Theorem failed_preflight_never_falls_back state overlay in_bounds :
  admission state overlay (quote_status false in_bounds) <> UseOrdinaryPreflush.
Proof. destruct state, overlay; discriminate. Qed.

Theorem attempted_prefix_failure_never_falls_back d observed p overlay quote :
  observed <> expected_prefix d \/ ReceiptedCheckpoint.may_select p = false ->
  admission (verify_prefix PossibleWrite d observed p) overlay quote = RefuseSync.
Proof.
  cbn. intros [Wrong | Failed].
  - destruct (same_receipts (expected_prefix d) observed) eqn:Match; [|reflexivity].
    apply equal_receipts in Match. contradiction.
  - now rewrite Failed, andb_false_r.
Qed.

Definition acknowledge state selection final_sync installed_view :=
  match state with
  | PrefixVerified => selection && final_sync && installed_view
  | _ => false
  end.

Theorem successful_reply_needs_prepare_selection_sync_and_view d observed p selection final_sync view :
  acknowledge (verify_prefix PossibleWrite d observed p) selection final_sync view = true ->
  observed = expected_prefix d /\ ReceiptedCheckpoint.may_select p = true /\
  selection = true /\ final_sync = true /\ view = true.
Proof.
  cbn. destruct (same_receipts (expected_prefix d) observed && ReceiptedCheckpoint.may_select p)
    eqn:Verified; [|discriminate].
  apply andb_true_iff in Verified as [Match Prepared].
  apply equal_receipts in Match. intros Success.
  apply andb_true_iff in Success as [SelectionAndSync View].
  apply andb_true_iff in SelectionAndSync as [Selection Sync].
  repeat split; assumption.
Qed.

Print Assumptions admitted_leaves_use_exact_live_generations.
Print Assumptions admitted_canonical_receipt_fits.
Print Assumptions exact_cap_can_admit.
Print Assumptions adapter_does_not_issue_a_stale_quote.
Print Assumptions only_untouched_overlay_can_fall_back.
Print Assumptions attempted_prefix_failure_never_falls_back.
Print Assumptions successful_reply_needs_prepare_selection_sync_and_view.
