(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.
Require Import Rename.

(* The adapter may use the staged name plan only after the stable graph
   receipt. The old open description retains its own immutable frame. An
   unlinked inode is not a target for publishing a new graph. *)
Definition projected {A} stable (before after : A) := if stable : bool then after else before.
Theorem unpublished_keeps_projection {A} (before after : A) :
  projected false before after = before.
Proof. reflexivity. Qed.
Definition open_binding {A} (_ : option nat) (pinned : A) := pinned.
Theorem replace_preserves_held_binding {A} (pin : A) :
  open_binding (Some 1) pin = open_binding None pin.
Proof. reflexivity. Qed.
Definition can_publish (stable linked : bool) := stable && linked.
Theorem detached_cannot_publish stable : can_publish stable false = false.
Proof. unfold can_publish; now rewrite andb_false_r. Qed.

Section VacantNativeMove.
  Context {K I : Type} (eq_key : forall x y : K, {x = y} + {x <> y}).
  Definition bindings := K -> option I.
  Definition move (old : bindings) src dst : bindings :=
    fun name => if eq_key name src then None
                else if eq_key name dst then old src else old name.

  Theorem vacant_move_exact (old : bindings) src dst inode :
    src <> dst -> old src = Some inode -> old dst = None ->
    move old src dst src = None /\ move old src dst dst = Some inode /\
    (forall k, k <> src -> k <> dst -> move old src dst k = old k).
  Proof.
    intros Diff Source Vacant. unfold move. split.
    - destruct (eq_key src src); congruence.
    - split.
      + destruct (eq_key dst src), (eq_key dst dst); congruence.
      + intros k NS ND. destruct (eq_key k src), (eq_key k dst); congruence.
  Qed.

  (* Recovery may take the two names from a candidate, but it does not
     select the candidate unless exact replanning from the old state agrees. *)
  Theorem exact_prepared_recovery (old candidate : bindings) src dst stable :
    candidate = move old src dst ->
    projected stable old candidate = projected stable old (move old src dst).
  Proof. now intros ->. Qed.
End VacantNativeMove.
Print Assumptions vacant_move_exact.
Print Assumptions exact_prepared_recovery.
