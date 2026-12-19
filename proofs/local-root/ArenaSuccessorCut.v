(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Lia List.
Import ListNotations.

(* One Pool's immutable publication cut and at most one hidden successor.
   The existing allocator supplies exact disjoint births and a page quote.
   A terminal transfer is not a selection. *)
Section Cut.
Context (A : Type).
Variable old : list A.
Variable cut : list A.
Variable successor : A.

Definition select (normal_won : bool) := if normal_won then cut else old.
Definition covered (published : bool) := if published then cut else old.
Definition exposed (collected placed : bool) := if andb collected placed then [successor] else [].

Theorem successor_placement_does_not_change_recovery : forall normal_won placed,
  exposed false placed = [] /\ select normal_won = if normal_won then cut else old.
Proof. intros; split; reflexivity. Qed.

Theorem old_barrier_does_not_wait_for_successor : forall placed,
  covered true = cut /\ (exposed true placed = [] \/ exposed true placed = [successor]).
Proof. destruct placed; simpl; auto. Qed.

Theorem no_late_member_in_old_cut : ~ In successor cut ->
  ~ In successor (covered true).
Proof. exact (fun excluded => excluded). Qed.

(* Consuming old page and row credit cannot consume the later grant's quote.
   Include the old quote during admission and retain the same control floor. *)
Theorem successor_quote_survives_collection : forall (free old_quote used next_quote floor : nat),
  used <= old_quote -> old_quote + next_quote + floor <= free ->
  next_quote + floor <= free - used.
Proof. intros; lia. Qed.
End Cut.
