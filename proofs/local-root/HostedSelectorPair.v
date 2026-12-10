(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive handoff := unposted | posted | verified | uncertain.
Definition may_retry s := match s with unposted => true | _ => false end.
Definition needs_custody s := match s with posted | uncertain => true | _ => false end.
Definition completed prior first second recheck := prior && first && second && recheck.
Definition may_apply s current :=
  match s with verified => current | _ => false end.

Theorem no_retry_after_rights_may_have_transferred s :
  needs_custody s = true -> may_retry s = false.
Proof. now destruct s. Qed.

Theorem both_copy_barriers_and_readbacks_are_required a b c d :
  completed a b c d = true -> a = true /\ b = true /\ c = true /\ d = true.
Proof. now destruct a, b, c, d. Qed.

Theorem owner_only_applies_exact_verified_completion s same :
  may_apply s same = true -> s = verified /\ same = true.
Proof. now destruct s. Qed.

Print Assumptions no_retry_after_rights_may_have_transferred.
Print Assumptions both_copy_barriers_and_readbacks_are_required.
Print Assumptions owner_only_applies_exact_verified_completion.
