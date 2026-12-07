(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.

(* Admission of a positional copy, not ordinary write(2). Readable source
   and valid regular files are assumed. If the destination handle is absent
   on the writeback path, an append writer makes the writer choice ambiguous. *)
Inductive mode := ReadOnly | Positional | Append.
Definition positional m := match m with Positional => true | _ => false end.
Definition append m := match m with Append => true | _ => false end.
Definition admit (exact : option mode) (live : list mode) :=
  match exact with Some m => positional m | None =>
    existsb positional live && negb (existsb append live) end.
Lemma exact_wins m live : admit (Some m) live = true <-> m = Positional.
Proof. destruct m; simpl; intuition congruence. Qed.
Lemma fallback_exact live : admit None live = true <->
  In Positional live /\ ~ In Append live.
Proof.
  unfold admit; rewrite andb_true_iff, negb_true_iff.
  assert (P : existsb positional live = true <-> In Positional live).
  { rewrite existsb_exists; split; [intros [m [H E]]; destruct m; simpl in E; congruence|
    intro H; exists Positional; auto]. }
  assert (A : existsb append live = true <-> In Append live).
  { rewrite existsb_exists; split; [intros [m [H E]]; destruct m; simpl in E; congruence|
    intro H; exists Append; auto]. }
  destruct (existsb append live); simpl in *; intuition congruence.
Qed.
(* Neither an explicit destination offset nor a zero count changes the mode. *)
Definition copy_result {S : Type} (exact : option mode) (live : list mode)
  (old : S) (perform : S -> S) := if admit exact live then perform old else old.
Lemma append_preserves {S} live (old:S) perform :
  copy_result (Some Append) live old perform = old.
Proof. reflexivity. Qed.
