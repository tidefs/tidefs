(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Strings.String Numbers.DecimalString.
From TideGuest Require Import Handles.
Import ListNotations.
Local Open Scope N_scope.
(* No dirty pages or metadata belong to this immutable file attachment. Never
   use this empty completion to acknowledge a writable attachment's barrier. *)
Inductive guard := Immutable | Owner | OpenFile | Supported.
Definition rules := [(Immutable,95);(Owner,13);(OpenFile,9);(Supported,22)].
Definition accepts ro owner held flags pad g := match g with
 | Immutable=>ro | Owner=>owner | OpenFile=>held
 | Supported=>(pad=?0) && ((flags=?0) || (flags=?1)) end.
Fixpoint decision (f:guard->bool) (rs:list (guard*N)) := match rs with
 | []=>0 | (g,e)::rest=>if f g then decision f rest else e end.
Definition status ro owner xs node fh flags pad := decision
 (accepts ro owner (match_node (find fh xs) node) flags pad) rules.
Theorem success_exact ro owner xs node fh flags pad : status ro owner xs node fh flags pad=0 <->
 ro=true /\ owner=true /\ find fh xs=Some node /\ pad=0 /\ (flags=0 \/ flags=1).
Proof. unfold status,rules;cbn [decision accepts];destruct ro,owner;try (split; intuition discriminate).
 destruct (match_node (find fh xs) node) eqn:H.
 - apply release_match_exact in H. destruct ((pad=?0) && ((flags=?0) || (flags=?1))) eqn:P;
   rewrite <- ?N.eqb_eq, <- ?orb_true_iff, <- ?andb_true_iff;rewrite ?P;intuition discriminate.
 - split;[discriminate| intros [_ [_ [F _]]];apply release_match_exact in F;congruence]. Qed.
Theorem never_writable owner xs n h flags pad : status false owner xs n h flags pad=95.
Proof. reflexivity. Qed.
Theorem released_is_bad xs n h flags pad : status true true (remove h xs) n h flags pad=9.
Proof. unfold status;rewrite removed;reflexivity. Qed.
(* The result carries the original ledger and no persistence request. The
   kernel and volume durability protocol are outside this model. *)
Definition step ro owner xs n h flags pad := (xs,status ro owner xs n h flags pad).
Theorem repeat_without_release ro owner xs n h flags pad : step ro owner (fst(step ro owner xs n h flags pad)) n h flags pad=step ro owner xs n h flags pad.
Proof. reflexivity. Qed.
Open Scope string_scope.
Definition bad g := match g with Immutable=>"!read_only"|Owner=>"request_owner != owner"|OpenFile=>"!held"|Supported=>"padding != 0 || flags > 1" end.
Definition digits (n:N) := NilZero.string_of_uint (N.to_uint n).
Fixpoint render (rs:list (guard*N)) := match rs with []=>"{ 0 }"|(g,e)::rest=>"if "++bad g++" { "++digits e++" } else "++render rest end.
Set Printing Width 1000.
Redirect "fsync-status" Eval vm_compute in render rules.
