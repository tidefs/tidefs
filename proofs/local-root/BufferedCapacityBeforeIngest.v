(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lists.List.
Import ListNotations.

(* The quote is computed from the authenticated content union after applying
   the proposed bytes to the existing dirty overlay. The bytes are still
   borrowed, not installed. This model assumes the quote is current. *)
Definition ingest {A : Type} (used limit : nat) (prior proposed : list A) :
  bool * list A :=
  if used <=? limit then (true, proposed) else (false, prior).

Theorem capacity_refusal_preserves_the_prior_overlay {A} used limit (prior proposed : list A) :
  limit < used -> ingest used limit prior proposed = (false, prior).
Proof. intro full. unfold ingest. now rewrite (proj2 (Nat.leb_gt _ _) full). Qed.

Theorem visible_proposal_requires_capacity {A} used limit (prior proposed after : list A) :
  ingest used limit prior proposed = (true, after) -> used <= limit /\ after = proposed.
Proof.
  unfold ingest. destruct (used <=? limit) eqn:fits; [|discriminate].
  intro admitted. injection admitted as <-. split; [now apply Nat.leb_le|reflexivity].
Qed.

Print Assumptions capacity_refusal_preserves_the_prior_overlay.
Print Assumptions visible_proposal_requires_capacity.

Module ThresholdIsolation.
(* The predecessor includes the accepted overlay, its undo and its grant.
   A retryable cut refusal doesn't admit the proposal. Once a cut succeeds,
   rollback of the proposed write has the durable predecessor as its base.
   This abstracts the storage contract for a clean refusal or verified cut. *)
Inductive cut := Refused | Selected | Unknown.
Inductive write_result := Rejected | Accepted | Fenced.
Definition threshold {A} (older base new : A) (prior : cut) (next : write_result) :=
  match prior with
  | Refused => (Rejected, older)
  | Unknown => (Fenced, older)
  | Selected =>
      match next with
      | Rejected => (Rejected, base)
      | Accepted => (Accepted, new)
      | Fenced => (Fenced, new)
      end
  end.

Lemma refuse_without_ingest {A} (older base new : A) next :
  threshold older base new Refused next = (Rejected, older).
Proof. reflexivity. Qed.

Lemma rollback_only_after_cut {A} (older base new : A) prior :
  threshold older base new prior Rejected = (Rejected, base) ->
  prior = Selected \/ older = base.
Proof. destruct prior; simpl; intro H; [right; now injection H | now left | discriminate]. Qed.

Lemma uncertain_cut_never_retries {A} (older base new : A) next :
  fst (threshold older base new Unknown next) = Fenced.
Proof. reflexivity. Qed.

Print Assumptions refuse_without_ingest.
Print Assumptions rollback_only_after_cut.
Print Assumptions uncertain_cut_never_retries.
End ThresholdIsolation.
