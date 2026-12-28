(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool.

Inductive state := Unadmitted | Held | Consumed | Failed.
Definition deliver (s : state) (exact copied : bool) :=
  match s with
  | Held => if exact && copied then Consumed else Failed
  | _ => s
  end.
Definition holds_credit (s : state) := match s with Held => true | _ => false end.

Theorem no_delivery_on_refusal exact copied : deliver Unadmitted exact copied = Unadmitted.
Proof. reflexivity. Qed.
Theorem bad_length_cannot_deliver copied : deliver Held false copied = Failed.
Proof. reflexivity. Qed.
Theorem short_transfer_cannot_deliver : deliver Held true false = Failed.
Proof. reflexivity. Qed.
Theorem credit_ends_at_transfer_terminal exact copied :
  holds_credit (deliver Held exact copied) = false.
Proof. destruct exact, copied; reflexivity. Qed.

Print Assumptions no_delivery_on_refusal.
Print Assumptions bad_length_cannot_deliver.
Print Assumptions short_transfer_cannot_deliver.
Print Assumptions credit_ends_at_transfer_terminal.
