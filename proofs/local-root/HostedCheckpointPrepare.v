(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.

Inductive result := Pending | Failed | Stable.
Inductive stage := Preparing | Selecting | Complete | Fenced.
Record witness := { incarnation : nat; frontier : nat; predecessor : nat }.
Definition exact a b := (incarnation a =? incarnation b) &&
                        (frontier a =? frontier b) &&
                        (predecessor a =? predecessor b).
Definition after_prepare completion reserved observed readback :=
  match completion with
  | Pending => Preparing
  | Failed => Fenced
  | Stable => if exact reserved observed && readback then Selecting else Fenced
  end.
Definition after_selection completion :=
  match completion with Pending => Selecting | Failed => Fenced | Stable => Complete end.

Theorem prepare_does_not_ack completion reserved observed readback :
  after_prepare completion reserved observed readback <> Complete.
Proof. destruct completion; simpl; try discriminate. destruct (_ && _); discriminate. Qed.

Theorem selection_requires_exact_stable_prepare completion reserved observed readback :
  after_prepare completion reserved observed readback = Selecting ->
  completion = Stable /\ reserved = observed /\ readback = true.
Proof.
  destruct completion; simpl; try discriminate.
  unfold exact. intros H.
  destruct (_ && _ && _ && _) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct E as (((I & F) & P) & R).
  apply Nat.eqb_eq in I, F, P.
  destruct reserved, observed; simpl in *; subst; auto.
Qed.

Theorem no_reply_before_terminal_selector completion :
  after_selection completion = Complete -> completion = Stable.
Proof. destruct completion; simpl; congruence. Qed.

Print Assumptions prepare_does_not_ack.
Print Assumptions selection_requires_exact_stable_prepare.
Print Assumptions no_reply_before_terminal_selector.

(* The executor lends bytes, not a verdict on this publication. A result
   is bound to the posted phase as well as the exact Pool turn. A later
   completion cannot discharge the other obligation. Reading itself never
   changes the stable root, even if the selecting sync has already won. *)
Module MemberReturn.
Inductive point := Prepared | Chosen.
Record observation := {
  issued : point; ticket : witness; span_ok : bool; ceiling_ok : bool;
  copies_ok : bool; canonical_ok : bool; semantic_ok : bool
}.
Inductive outcome := Await | Stop | IssueChoice | Deliver.
Definition accept p t (o : observation) :=
  if exact t (ticket o) && span_ok o && ceiling_ok o then
    match p, issued o with
    | Prepared, Prepared => IssueChoice
    | Chosen, Chosen =>
        if copies_ok o && canonical_ok o && semantic_ok o then Deliver else Stop
    | _, _ => Stop
    end
  else Stop.
Definition join p t barrier (reply : option observation) :=
  match barrier, reply with
  | Failed, _ => Stop
  | Stable, Some o => accept p t o
  | _, _ => Await
  end.
Theorem choice_only_after_observed_prepare p t b reply :
  join p t b reply = IssueChoice ->
  b = Stable /\ p = Prepared /\ exists o, reply = Some o /\ issued o = Prepared /\
    exact t (ticket o) = true /\ span_ok o = true /\ ceiling_ok o = true.
Proof.
  destruct b, reply as [o|]; simpl; try discriminate.
  unfold accept. destruct (exact t (ticket o) && span_ok o && ceiling_ok o) eqn:E; try discriminate.
  repeat rewrite andb_true_iff in E. destruct p, (issued o) eqn:I; try discriminate.
  - intros _. split; [reflexivity|]. split; [reflexivity|]. exists o; intuition.
  - destruct (_ && _ && _); discriminate.
Qed.
Theorem delivery_needs_both_layers p t b reply :
  join p t b reply = Deliver ->
  b = Stable /\ p = Chosen /\ exists o, reply = Some o /\ issued o = Chosen /\
    exact t (ticket o) = true /\ span_ok o = true /\ ceiling_ok o = true /\
    copies_ok o = true /\ canonical_ok o = true /\ semantic_ok o = true.
Proof.
  destruct b, reply as [o|]; simpl; try discriminate.
  unfold accept. destruct (exact t (ticket o) && span_ok o && ceiling_ok o) eqn:E; try discriminate.
  destruct p, (issued o) eqn:I; try discriminate.
  destruct (copies_ok o && canonical_ok o && semantic_ok o) eqn:Checked; try discriminate.
  repeat rewrite andb_true_iff in E. repeat rewrite andb_true_iff in Checked.
  intros _. split; [reflexivity|]. split; [reflexivity|]. exists o; intuition.
Qed.
(* The observed birth is not a position inferred from the end of the
   append. A caller that has not returned the checked pairs cannot spend
   the full barrier, even on an otherwise unchanged ticket. *)
Record seal := { cut : witness; birth : nat }.
Definition redeem (full : option seal) (held : witness) selected consumed quiet :=
  (match full with
   | Some s => exact (cut s) held && (birth s =? selected) && consumed && quiet
   | None => false
   end, @None seal).
Theorem use_needs_checked_birth s held selected consumed quiet :
  fst (redeem (Some s) held selected consumed quiet) = true ->
  exact (cut s) held = true /\ birth s = selected /\ consumed = true /\ quiet = true.
Proof.
  cbn [redeem fst]. repeat rewrite andb_true_iff. rewrite Nat.eqb_eq. intuition.
Qed.
Theorem no_second_use t held selected consumed quiet later :
  fst (redeem (snd (redeem t held selected consumed quiet)) later selected true true) = false.
Proof. reflexivity. Qed.
Print Assumptions choice_only_after_observed_prepare.
Print Assumptions delivery_needs_both_layers.
Print Assumptions use_needs_checked_birth.
Print Assumptions no_second_use.
End MemberReturn.
