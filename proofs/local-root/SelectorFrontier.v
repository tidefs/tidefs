(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

Inductive frontier := open | held | fenced.
Inductive event := reserve | exact_pair | wrong_pair | abandon.

Definition update f e :=
  match f, e with
  | open, reserve => held
  | held, exact_pair => open
  | held, wrong_pair | held, abandon => fenced
  | _, _ => f
  end.

Definition may_append f := match f with open => true | _ => false end.
Definition may_install_body f within_reserved_range :=
  match f with fenced => false | _ => within_reserved_range end.

Theorem held_frontier_excludes_appends : may_append held = false.
Proof. reflexivity. Qed.

Theorem independent_body_needs_exact_range in_range :
  may_install_body held in_range = true -> in_range = true.
Proof. exact (fun H => H). Qed.

Theorem only_exact_pair_releases_frontier e :
  may_append (update held e) = true -> e = exact_pair.
Proof. now destruct e. Qed.

Theorem no_late_completion_unfences e : update fenced e = fenced.
Proof. now destruct e. Qed.

Print Assumptions only_exact_pair_releases_frontier.
Print Assumptions no_late_completion_unfences.
