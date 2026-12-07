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

(* An existing row keeps its capture generation; a new row may select only
   the predecessor generation. The walker compares the complete typed edge,
   including member address, allocation generation and logical frame. *)
Inductive origin := Existing | Predecessor.
Definition origin_ok o same_capture parent_capture :=
 match o with Existing=>same_capture | Predecessor=>parent_capture end : bool.
Theorem cannot_rebind_existing eq_parent : origin_ok Existing false eq_parent=false.
Proof. reflexivity. Qed.
Theorem cannot_capture_other_generation eq_old : origin_ok Predecessor eq_old false=false.
Proof. reflexivity. Qed.
Definition origin_expr o := match o with Existing=>"*g == captured" | Predecessor=>"captured == view.root.stamp.generation" end.
Redirect "existing_capture" Eval vm_compute in (origin_expr Existing).
Redirect "new_capture" Eval vm_compute in (origin_expr Predecessor).

(* On the admin path the socket instance and the verified parent generation
   are separate checks. Only the live owner may perform the second check. *)
Inductive binding := Attachment | Generation.
Definition admit (same_instance same_generation has_space:bool) :=
  same_instance && same_generation && has_space.
Theorem no_stale_or_unfunded_capture i g space : admit i g space=true -> i=true /\ g=true /\ space=true.
Proof. unfold admit;rewrite !andb_true_iff;tauto. Qed.
Definition bind_rust b := match b with Attachment=>"q[8..24] == token[..]" | Generation=>"expected == current" end.
Redirect "capture_instance" Eval vm_compute in (bind_rust Attachment).
Redirect "capture_generation" Eval vm_compute in (bind_rust Generation).
