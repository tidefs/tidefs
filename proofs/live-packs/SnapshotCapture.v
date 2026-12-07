(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia Strings.String.
(* Row preservation and exact source-map validation are performed by the graph
   walker. This guard additionally isolates capture from other catalog edits. *)
Inductive rule := NoNew | OneNew | SameCatalog | OrR (a b:rule) | AndR (a b:rule).
Definition capture := OrR NoNew (AndR OneNew SameCatalog).
Fixpoint eval r n same := match r with NoNew=>Nat.eqb n 0 | OneNew=>Nat.eqb n 1 | SameCatalog=>same | OrR a b=>eval a n same || eval b n same | AndR a b=>eval a n same && eval b n same end.
Theorem isolated n same: eval capture n same=true <-> n=0 \/ (n=1 /\ same=true).
Proof. simpl;rewrite orb_true_iff,andb_true_iff,!Nat.eqb_eq;tauto. Qed.
Local Open Scope string_scope.
Fixpoint emit r := match r with NoNew=>"added == 0" | OneNew=>"added == 1" | SameCatalog=>"unchanged_catalog" | OrR a b=>emit a ++ " || (" ++ emit b ++ ")" | AndR a b=>emit a ++ " && " ++ emit b end.
Set Printing Width 1000000.
Redirect "snapshot_capture" Eval vm_compute in (emit capture).
