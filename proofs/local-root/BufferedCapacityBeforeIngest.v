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
