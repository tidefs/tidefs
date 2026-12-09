(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Receive.
Context {root object : Type}.
Variable needs : root -> list object.
Variable durable : object -> Prop.
Definition readable r := Forall durable (needs r).
(* The Pool's atomic selector and the staging directory rename are the two
   publication boundaries. A prepared candidate is not an openable target. *)
Inductive finish (old : option root) (candidate : root) : option root -> bool -> Prop :=
| BeforeSelection : finish old candidate old false
| AfterSelection : readable candidate -> finish old candidate (Some candidate) false
| Ack : readable candidate -> finish old candidate (Some candidate) true.
Theorem ack_selects_readable old r opened : finish old r opened true -> opened = Some r /\ readable r.
Proof. intro H; inversion H; auto. Qed.
Theorem interrupted_keeps_complete_view old r opened :
  finish old r opened false -> opened = old \/ (opened = Some r /\ readable r).
Proof. intro H; inversion H; auto. Qed.
End Receive.
