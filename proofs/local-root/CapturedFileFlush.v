(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

Inductive Materialization := Guarded | Prepared | Refused.

(* Current is the owner's comparison of the exact buffered image, not
   a worker assertion. Encoding cannot select a root. *)
Definition materialization (current encoded : bool) : Materialization :=
  match current, encoded with
  | false, _ => Guarded
  | true, true => Prepared
  | true, false => Refused
  end.

Theorem prepared_requires_current current encoded :
  materialization current encoded = Prepared -> current = true.
Proof. destruct current, encoded; discriminate || reflexivity. Qed.

Theorem obsolete_error_uses_guarded_path : materialization false false = Guarded.
Proof. reflexivity. Qed.

Definition may_reply (still_mounted barrier_succeeded : bool) :=
  andb still_mounted barrier_succeeded.

Theorem preparation_alone_cannot_reply still_mounted :
  may_reply still_mounted false = false.
Proof. destruct still_mounted; reflexivity. Qed.

Print Assumptions prepared_requires_current.
Print Assumptions obsolete_error_uses_guarded_path.
Print Assumptions preparation_alone_cannot_reply.
