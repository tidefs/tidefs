(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.PeanoNat.

(* The closure owns a logical predecessor and the exact immutable dependency
   order. Physical append shape may be repriced; custody may never be retried. *)
Record closure := Closed {
  predecessor : nat;
  successor : nat;
  dependencies : list nat
}.

Inductive disposition := CleanDecline | Posted | Uncertain.
Definition guarded live (offer : closure) result : option closure :=
  match result with
  | CleanDecline => if Nat.eqb live (predecessor offer) then Some offer else None
  | Posted | Uncertain => None
  end.

Theorem decline_preserves_exact_closure live offer later :
  guarded live offer CleanDecline = Some later ->
  later = offer /\ live = predecessor offer.
Proof.
  unfold guarded.
  destruct (Nat.eqb live (predecessor offer)) eqn:H; try discriminate.
  intro E. injection E as E. subst later.
  split; [reflexivity | exact (proj1 (Nat.eqb_eq _ _) H)].
Qed.

Theorem custody_never_enters_guarded live offer :
  guarded live offer Posted = None /\ guarded live offer Uncertain = None.
Proof. split; reflexivity. Qed.

Print Assumptions decline_preserves_exact_closure.
Print Assumptions custody_never_enters_guarded.
