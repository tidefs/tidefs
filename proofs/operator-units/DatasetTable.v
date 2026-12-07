(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

Definition width (header : nat) (cells : list nat) := fold_right Nat.max header cells.

Lemma width_covers_cells : forall header cells cell,
  In cell (header :: cells) -> cell <= width header cells.
Proof.
  intros header cells; induction cells as [|first rest IH]; simpl.
  - intros cell [->|[]]; lia.
  - intros cell [Heq|[Heq|Hin]].
    + subst. specialize (IH cell (or_introl eq_refl)); lia.
    + subst; lia.
    + specialize (IH cell (or_intror Hin)); lia.
Qed.

(* Padding never clips a cell. In both justifications the next column starts
   at the same offset, after the common column width and two spaces. *)
Theorem aligned_next_column : forall header cells cell,
  In cell (header :: cells) ->
  let w := width header cells in
  cell + (w - cell) + 2 = w + 2 /\ (w - cell) + cell + 2 = w + 2.
Proof. intros; pose proof (width_covers_cells _ _ _ H); simpl; lia. Qed.
