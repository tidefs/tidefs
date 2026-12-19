(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The verified predecessor supplies each unique directory identity, the
   exact source and destination bindings, and the destination ancestry check.
   A replacement retires only an empty victim, not any source descendants. *)
Record directory := Dir { inode : nat; children : list nat; links : nat }.
Record bindings := Bindings {
  from_name : option directory; to_name : directory;
  unrelated : list directory; retired : list nat
}.

Definition eligible (no_replace within_source : bool) (source victim : directory) :=
  negb no_replace && negb within_source && negb (inode source =? inode victim) &&
  match children victim with [] => links victim =? 2 | _ => false end.

Definition plan (no_replace within_source : bool) (before : bindings) :=
  match from_name before with
  | Some src =>
      if eligible no_replace within_source src (to_name before) then
        Some (Bindings None src (unrelated before) (inode (to_name before) :: retired before))
      else None
  | None => None
  end.

(* Only owner selection, or exact independent replanning of the prepared
   graph during repair, can expose the whole new state. *)
Definition recover (selected exact : bool) (before : bindings) (staged : option bindings) :=
  if selected && exact then match staged with Some next => next | None => before end
  else before.

Theorem no_replace_or_cycle_refuses nr cycle before :
  nr = true \/ cycle = true -> plan nr cycle before = None.
Proof.
  intros [H | H]; rewrite H; unfold plan, eligible; destruct (from_name before); simpl; auto.
  destruct nr; reflexivity.
Qed.

Theorem nonempty_refuses nr cycle before :
  children (to_name before) <> [] -> plan nr cycle before = None.
Proof.
  intros H; unfold plan, eligible. destruct (from_name before); [|reflexivity].
  destruct (children (to_name before)); [contradiction|]. now rewrite andb_false_r.
Qed.

Theorem exact_replacement before src :
  from_name before = Some src -> eligible false false src (to_name before) = true ->
  let after := recover true true before (plan false false before) in
  from_name after = None /\ to_name after = src /\
  unrelated after = unrelated before /\ retired after = inode (to_name before) :: retired before.
Proof. intros B E. unfold recover, plan; rewrite B, E. cbn; auto. Qed.

Theorem no_partial_selection selected exact before staged :
  (selected = false \/ exact = false \/ staged = None) ->
  recover selected exact before staged = before.
Proof. intros [H | [H | H]]; rewrite H; unfold recover; destruct selected, exact; reflexivity. Qed.

Definition parent_counts (cross : bool) (old new : nat) : nat * nat :=
  (* Same parent: both observations denote the one rewritten inode. *)
  (pred old, if cross then new else pred old).

Theorem replacement_counts old new :
  3 <= old -> 3 <= new ->
  2 <= fst (parent_counts true old new) /\
  snd (parent_counts true old new) = new /\
  fst (parent_counts true old new) + snd (parent_counts true old new) + 1 = old + new /\
  parent_counts false old old = (pred old, pred old).
Proof. intros O N. destruct old; [lia|]. unfold parent_counts. simpl. repeat split; try reflexivity; lia. Qed.

Definition displaced (victim : directory) := Dir (inode victim) [] 0.

Theorem held_displaced_never_retargets source victim :
  eligible false false source victim = true ->
  let handle := displaced victim in
  inode handle = inode victim /\ inode handle <> inode source /\
  links handle = 0 /\ children handle = [].
Proof.
  unfold eligible. intros E. apply andb_true_iff in E as [D _].
  cbn in D. apply negb_true_iff, Nat.eqb_neq in D. cbn; intuition congruence.
Qed.

Print Assumptions no_replace_or_cycle_refuses.
Print Assumptions nonempty_refuses.
Print Assumptions exact_replacement.
Print Assumptions no_partial_selection.
Print Assumptions replacement_counts.
Print Assumptions held_displaced_never_retargets.
