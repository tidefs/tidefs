(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith List Lia Permutation.
Import ListNotations.

(* Each member has at most slots indexed receipt rows. Within one row,
   binding and receipt decode precede generation conflict, then epoch order.
   Store frame errors outrank all three semantic errors on that member. *)
Inductive failure_kind := Frame | Decode | Generation | Epoch.
Definition rank slots right row kind :=
  (if right : bool then 4 * slots else 0) +
  match kind with
  | Frame => row
  | Decode => slots + 3 * row
  | Generation => slots + 3 * row + 1
  | Epoch => slots + 3 * row + 2
  end.

Lemma kind_fits slots row kind : row < slots -> rank slots false row kind < 4 * slots.
Proof. destruct kind; cbn; lia. Qed.

Theorem first_member_outranks_second slots a b ka kb :
  a < slots -> rank slots false a ka < rank slots true b kb.
Proof.
  intro A. pose proof (kind_fits slots a ka A). destruct ka, kb; cbn in *; lia.
Qed.

Theorem frame_outranks_semantics slots right a b kind :
  a < slots -> kind <> Frame -> rank slots right a Frame < rank slots right b kind.
Proof. destruct right, kind; cbn; intros; try contradiction; lia. Qed.

Theorem earlier_semantic_row_outranks_later slots right a b ka kb :
  a < b -> ka <> Frame -> kb <> Frame -> rank slots right a ka < rank slots right b kb.
Proof. destruct right, ka, kb; cbn; intros; try contradiction; lia. Qed.

Theorem semantic_checks_keep_order slots right row :
  rank slots right row Decode < rank slots right row Generation /\
  rank slots right row Generation < rank slots right row Epoch.
Proof. destruct right; cbn; lia. Qed.

(* The paired walk can discover errors out of baseline order. Take the
   minimum rank; no error is published until the walkthrough completes.
   This assumes the same required slots and exact frame/decoder outcomes. *)
Definition earlier a b := match a, b with
  | None, v | v, None => v
  | Some x, Some y => Some (Nat.min x y)
  end.

Lemma earlier_swap a b c : earlier a (earlier b c) = earlier b (earlier a c).
Proof.
  destruct a as [a|], b as [b|], c as [c|]; simpl; try reflexivity.
  - rewrite !Nat.min_assoc. now rewrite (Nat.min_comm a b).
  - now rewrite (Nat.min_comm a b).
Qed.

Theorem paired_walk_preserves_first_failure xs ys :
  Permutation xs ys -> fold_right earlier None xs = fold_right earlier None ys.
Proof.
  induction 1; simpl; try reflexivity.
  - now rewrite IHPermutation.
  - apply earlier_swap.
  - now transitivity (fold_right earlier None l').
Qed.

Print Assumptions first_member_outranks_second.
Print Assumptions frame_outranks_semantics.
Print Assumptions earlier_semantic_row_outranks_later.
Print Assumptions semantic_checks_keep_order.
Print Assumptions paired_walk_preserves_first_failure.
