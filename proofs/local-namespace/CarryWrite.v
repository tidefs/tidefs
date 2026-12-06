(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith PeanoNat Bool Lia.
Require Import SparseWrite.
Import ListNotations.
Inductive change := Hole | Carry | Stage.
Definition choose keep_mapping same := if keep_mapping:bool then if same:bool then Carry else Stage else Hole.
Definition bytes_eq (a b:list N) := if list_eq_dec N.eq_dec a b then true else false.
Lemma bytes_eq_exact a b : bytes_eq a b=true <-> a=b.
Proof. unfold bytes_eq;destruct list_eq_dec;intuition congruence. Qed.
Definition result width old new c := match c with Hole=>repeat 0%N width | Carry=>old | Stage=>new end.
Theorem overlay_exact prefix before after suffix :
 let old:=prefix++before++suffix in let new:=prefix++after++suffix in
 result (length new) old new (choose (stored new) (bytes_eq before after))=new.
Proof. cbn zeta. unfold choose. destruct (stored _) eqn:S; [|symmetry;now apply hole_exact].
 destruct (bytes_eq before after) eqn:E;cbn;auto. now apply bytes_eq_exact in E;subst. Qed.
Theorem absent_source_never_carried n m k after :
 choose (stored (repeat 0%N n ++ after ++ repeat 0%N k)) (bytes_eq (repeat 0%N m) after)<>Carry.
Proof. unfold choose. destruct (stored _) eqn:S;try discriminate.
 destruct (bytes_eq _ after) eqn:E;try discriminate. apply bytes_eq_exact in E;subst after.
 rewrite <- !repeat_app in S. assert (H:stored (repeat 0%N (n+(m+k)))=false)
 by (apply hole_exact;rewrite repeat_length;reflexivity). congruence. Qed.
Definition counted (c:change) := match c with Hole=>(0,0) | Carry=>(1,0) | Stage=>(1,1) end.
Fixpoint cost (cs:list change):nat*nat := match cs with []=>(0,0) | c::r=>
 let '(a,b):=counted c in let '(m,d):=cost r in (a+m,b+d) end.
Definition needs_data c := match c with Stage=>true | _=>false end.
Definition mapped c := match c with Hole=>false | _=>true end.
Theorem cost_exact cs : cost cs=(length(filter mapped cs),length(filter needs_data cs)).
Proof. induction cs as [|c cs IH];cbn;auto. rewrite IH;destruct c;reflexivity. Qed.

(* Carry needs one map row but no new data frame. Every nonempty request
   still publishes three metadata frames, even if it carries every chunk. *)
Definition fits limit free untouched cs := let '(rows,data):=cost cs in
 (untouched+rows<=?limit) && (data+3<=?free).
Theorem budget_exact limit free untouched cs : fits limit free untouched cs=true <->
 untouched+length(filter mapped cs)<=limit /\ length(filter needs_data cs)+3<=free.
Proof. unfold fits;rewrite cost_exact,andb_true_iff,!Nat.leb_le;tauto. Qed.

From Stdlib Require Import Strings.String.
Local Open Scope string_scope.
Definition arm c := match c with Hole=>"Change::Hole" | Carry=>"Change::Carry" | Stage=>"Change::Stage" end.
Definition render := "match (keep_mapping, same) {
    (true, true) => " ++ arm (choose true true) ++ ",
    (true, false) => " ++ arm (choose true false) ++ ",
    (false, true) => " ++ arm (choose false true) ++ ",
    (false, false) => " ++ arm (choose false false) ++ ",
}".
Redirect "chunk-change" Eval vm_compute in render.
