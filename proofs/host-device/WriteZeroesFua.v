(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* Applies to ordinary data writes and write-zeroes alike. The backend owns
   current-call durability; mutation success alone is not that evidence. *)
Inductive Mutation := Write | WriteZeroes.
Inductive Effect := Refused | NeedBarrier | Complete.
Definition after_mutation (_ : Mutation) (fua changed : bool) :=
  if changed then if fua then NeedBarrier else Complete else Refused.
Definition after_barrier phase (durable : bool) :=
  match phase with
  | NeedBarrier => if durable then Complete else Refused
  | _ => phase
  end.

Theorem fua_success_requires_mutation_and_durability op changed durable :
  after_barrier (after_mutation op true changed) durable = Complete <->
  changed = true /\ durable = true.
Proof. destruct changed, durable; simpl; intuition discriminate. Qed.

Theorem plain_zeroes_has_no_extra_barrier :
  after_mutation WriteZeroes false true = Complete.
Proof. reflexivity. Qed.

Print Assumptions fua_success_requires_mutation_and_durability.
Print Assumptions plain_zeroes_has_no_extra_barrier.
