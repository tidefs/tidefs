(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The owner holds the current authority. Each manifest edge has either
   an exact witness (cost zero) or a strict check that costs one ticket.
   Envelopes, catalog visits and media sizes are independently bounded.
   This model does not certify the witness or prove time and I/O bounds. *)
Fixpoint spend (tickets : nat) (misses : list bool) : option nat :=
  match misses with
  | [] => Some tickets
  | false :: rest => spend tickets rest
  | true :: rest => match tickets with
                    | 0 => None
                    | S remaining => spend remaining rest
                    end
  end.

Definition select (hard scoped : bool) (tickets : nat) (misses : list bool) :=
  if hard || negb scoped then true else
  match spend tickets misses with Some _ => true | None => false end.

Lemma spend_exact tickets misses left :
  spend tickets misses = Some left ->
  length (filter (fun x => x) misses) + left = tickets.
Proof.
  revert tickets. induction misses as [|[|] rest IH]; intros tickets H; simpl in *.
  - now injection H as <-.
  - destruct tickets; [discriminate|]. apply IH in H. lia.
  - now apply IH in H.
Qed.

Theorem soft_selected_only_after_full_check tickets misses :
  select false true tickets misses = true ->
  length (filter (fun x => x) misses) <= tickets.
Proof.
  unfold select. simpl. destruct (spend tickets misses) eqn:H; [|discriminate].
  intros _. apply spend_exact in H. lia.
Qed.

Definition handoff (selected : bool) (debt : list nat) := if selected then [] else debt.
Theorem incomplete_soft_leaves_debt tickets misses (debt : list nat) :
  spend tickets misses = None -> handoff (select false true tickets misses) debt = debt.
Proof. unfold select, handoff. now intros ->. Qed.

Theorem hard_pressure_ignores_soft_limit scoped tickets misses :
  select true scoped tickets misses = true.
Proof. reflexivity. Qed.

Print Assumptions soft_selected_only_after_full_check.
Print Assumptions incomplete_soft_leaves_debt.
Print Assumptions hard_pressure_ignores_soft_limit.
