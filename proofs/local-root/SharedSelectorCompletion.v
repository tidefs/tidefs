(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive attempt := refused | prepared | accepted | fenced.
Definition may_fallback a := match a with refused => true | _ => false end.
Definition complete a exact_owner exact_member final_barrier :=
  match a with
  | prepared => if exact_owner && exact_member && final_barrier then accepted else fenced
  | _ => a
  end.

Theorem no_fallback_after_prepare a b c :
  may_fallback (complete prepared a b c) = false.
Proof. now destruct a, b, c. Qed.

Theorem only_exact_and_durable_accepts a b c :
  complete prepared a b c = accepted -> a = true /\ b = true /\ c = true.
Proof. now destruct a, b, c. Qed.

Print Assumptions no_fallback_after_prepare.
Print Assumptions only_exact_and_durable_accepts.
