(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool.

(* Project the selected Pool composition onto its dataset references and
   catalog. Dirty filesystem state is not an input. An uncertain attempt
   fences the owner; recovery, not this transition, decides old or new. *)
Section Publication.
Context {Roots Catalog : Type}.
Inductive Outcome := Refused | Uncertain | Durable.
Definition select (old : Roots * Catalog) (staged : Catalog) (result : Outcome)
    : (Roots * Catalog) * bool :=
  match result with
  | Refused => (old, false)
  | Uncertain => (old, true)
  | Durable => ((fst old, staged), false)
  end.

Theorem same_selected_roots old staged result :
  fst (fst (select old staged result)) = fst old.
Proof. destruct result; reflexivity. Qed.

Theorem selects_catalog_only_on_success old staged :
  fst (select old staged Refused) = old /\
  fst (select old staged Uncertain) = old /\
  fst (select old staged Durable) = (fst old, staged).
Proof. repeat split; reflexivity. Qed.

Theorem uncertain_needs_reopen old staged :
  snd (select old staged Uncertain) = true.
Proof. reflexivity. Qed.
End Publication.

Print Assumptions same_selected_roots.
Print Assumptions selects_catalog_only_on_success.
Print Assumptions uncertain_needs_reopen.
