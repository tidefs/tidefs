(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* One Pool member under the exclusive publication owner. Footprints include
   the successful record and barrier costs that advance the append head.
   Preparing immutable dependencies leaves the checkpoint budget intact. *)
Definition payload_fits free payload publication recovery :=
  payload + publication + recovery <=? free.

Theorem admitted_payload_preserves_publication free payload publication recovery actual :
  payload_fits free payload publication recovery = true ->
  actual <= payload -> publication + recovery <= free - actual.
Proof. unfold payload_fits. rewrite Nat.leb_le. lia. Qed.

(* Immutable metadata/semantic objects do not move the selected root. The
   existing checkpoint changes only at final publication. Failed preflight
   predicts neither media errors nor the outcome of an attempted barrier. *)
Record member_plan := {
  free_bytes : nat;
  preparation : nat;
  checkpoint : nat;
  recovery : nat
}.

Definition valid_plan m := payload_fits (free_bytes m) (preparation m)
  (checkpoint m) (recovery m).

Definition admitted := forallb valid_plan.

Theorem admitted_keeps_each_checkpoint plans m preparation_spent :
  admitted plans = true -> In m plans -> preparation_spent <= preparation m ->
  checkpoint m + recovery m <= free_bytes m - preparation_spent.
Proof.
  unfold admitted. rewrite forallb_forall. intros H Hin S.
  specialize (H m Hin). unfold valid_plan in H.
  eapply admitted_payload_preserves_publication; eassumption.
Qed.

Definition try_plan (current successor : nat) plans :=
  if admitted plans then successor else current.

Theorem insufficient_member_cannot_install_successor plans m current successor :
  In m plans -> free_bytes m < preparation m + checkpoint m + recovery m ->
  try_plan current successor plans = current.
Proof.
  unfold try_plan. intros Hin H. destruct (admitted plans) eqn:E; [|reflexivity].
  pose proof (admitted_keeps_each_checkpoint plans m (preparation m) E Hin (Nat.le_refl _)).
  unfold admitted in E. rewrite forallb_forall in E. specialize (E m Hin).
  unfold valid_plan, payload_fits in E. apply Nat.leb_le in E. lia.
Qed.

(* A refill may settle an already admitted prefix before retrying. Its
   successor includes a differently sized content manifest. The quote is
   scoped to one owner borrow and the selected identity; this does not model
   concurrency or claim that a concrete encoder supplies these bounds. *)
Inductive refill_frontier :=
  | Unselected
  | Uncertain
  | Verified (identity tail : nat).

Definition admit_refill frontier quoted_identity protected content publication recovery :=
  match frontier with
  | Verified identity tail =>
      (quoted_identity =? identity) &&
      payload_fits tail (protected + content) publication recovery
  | _ => false
  end.

Theorem admitted_refill_preserves_other_claims_and_publication
    frontier quoted_identity protected content publication recovery actual :
  admit_refill frontier quoted_identity protected content publication recovery = true ->
  actual <= content ->
  exists tail, frontier = Verified quoted_identity tail /\
    protected + publication + recovery <= tail - actual.
Proof.
  destruct frontier; simpl; try discriminate.
  rewrite andb_true_iff, Nat.eqb_eq. intros [-> Fits] Spent.
  unfold payload_fits in Fits. apply Nat.leb_le in Fits.
  exists tail. split; [reflexivity|lia].
Qed.

Theorem stale_refill_quote_cannot_admit identity tail stale protected content publication recovery :
  stale <> identity ->
  admit_refill (Verified identity tail) stale protected content publication recovery = false.
Proof. simpl. intros H. apply Nat.eqb_neq in H. now rewrite H. Qed.

(* The incremental delta was four in the old buffer. The clean successor
   owes five, including a new manifest. Old exact credit is insufficient. *)
Example post_commit_manifest_can_make_the_old_delta_insufficient :
  admit_refill (Verified 1 4) 1 0 4 0 0 = true /\
  admit_refill (Verified 2 4) 1 0 4 0 0 = false /\
  admit_refill (Verified 2 4) 2 0 5 0 0 = false.
Proof. repeat split; reflexivity. Qed.

(* The bounded singleton publisher charges every candidate dependency as
   new, even when the exact plan will reuse some. The Pool retains the
   owner and selected frontier between the bound and the actual plan.
   Metadata receives no exception to the held Data floor on this path. *)
Definition quote_combined (free limit held root : nat) (possible : list nat) :=
  let demand := root + fold_right Nat.add 0 possible in
  (demand <=? limit) && (demand + held <=? free).

Inductive actual_costs : list nat -> list nat -> Prop :=
  | actual_empty : actual_costs [] []
  | actual_covered cost bound spent quoted :
      cost <= bound -> actual_costs spent quoted ->
      actual_costs (cost :: spent) (bound :: quoted).

Lemma sum_actual_costs spent quoted : actual_costs spent quoted ->
  fold_right Nat.add 0 spent <= fold_right Nat.add 0 quoted.
Proof. induction 1; simpl; lia. Qed.

Theorem admitted_combined_preserves_held_credit
    free limit held root actual_root possible spent :
  quote_combined free limit held root possible = true ->
  actual_root <= root -> actual_costs spent possible ->
  held <= free - (actual_root + fold_right Nat.add 0 spent).
Proof.
  unfold quote_combined. rewrite andb_true_iff, !Nat.leb_le.
  intros [_ Fit] Root Costs. apply sum_actual_costs in Costs. lia.
Qed.

(* Only the read-only quote can decline to the serial publisher. After an
   append is attempted, an error is returned, even if it is ENOSPC. A
   seal does not acknowledge the new filesystem until selection is verified.
   This model takes authentication, I/O and selector evidence as inputs. *)
Inductive combined_result := Serial | Failed | Published.

Definition combined_attempt admitted prepared selected :=
  if admitted : bool then
    if prepared && selected then Published else Failed
  else Serial.

Theorem only_unattempted_combined_publication_falls_back admitted prepared selected :
  combined_attempt admitted prepared selected = Serial -> admitted = false.
Proof. destruct admitted, prepared, selected; simpl; congruence. Qed.

Theorem combined_publication_requires_prepare_and_selection admitted prepared selected :
  combined_attempt admitted prepared selected = Published ->
  admitted = true /\ prepared = true /\ selected = true.
Proof. destruct admitted, prepared, selected; simpl; intuition discriminate. Qed.

Print Assumptions admitted_combined_preserves_held_credit.
Print Assumptions only_unattempted_combined_publication_falls_back.
Print Assumptions combined_publication_requires_prepare_and_selection.

(* The retained-snapshot read is a fresh check of the typed predecessor;
   equality of the observed and required identities is assumed exact. A
   filesystem-only publication carries the same selected snapshot map.
   Install, rewrite and unreadable snapshots cannot take that path. *)
Section RetainedSnapshots.
  Context {K R : Type}.
  Variable exact : R -> R -> bool.
  Hypothesis exact_refines_identity : forall a b, exact a b = true -> a = b.

  Definition unchanged_retained
      (selected : K -> option R) (required : K * R) : bool :=
    match selected (fst required) with
    | Some observed => exact observed (snd required)
    | None => false
    end.

  Theorem verified_retained_roots_can_remain_inherited selected required k root :
    forallb (unchanged_retained selected) required = true ->
    In (k, root) required -> selected k = Some root.
  Proof.
    rewrite forallb_forall. intros Verified Named.
    specialize (Verified (k, root) Named).
    unfold unchanged_retained in Verified; simpl in Verified.
    destruct (selected k) as [observed|]; try discriminate.
    now apply exact_refines_identity in Verified; subst.
  Qed.
End RetainedSnapshots.
Print Assumptions verified_retained_roots_can_remain_inherited.
