(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
(* Dispatch is over OS argument boundaries. One empty byte string is still
   an operand. Nothing about the contents of a word grants a fixed command. *)
Inductive decision := Invoke | Refuse.
Definition decide {word:Type} (extra:option word) :=
 match extra with None=>Invoke | Some _=>Refuse end.
Definition dispatch {word A:Type} (args:list word) (run:unit->A) :=
 match decide (hd_error args) with Invoke=>Some (run tt) | Refuse=>None end.
Lemma invokes_exact {word A} (args:list word) (run:unit->A) :
 dispatch args run=Some (run tt) <-> args=[].
Proof. destruct args;cbn;split;congruence. Qed.
Lemma extra_never_invokes {word A} (w:word) tail (run:unit->A) :
 dispatch (w::tail) run=None.
Proof. reflexivity. Qed.
