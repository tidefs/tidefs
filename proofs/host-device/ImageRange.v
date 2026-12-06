(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool.
Import ListNotations.
(* A core range mutation returns a plan, even when it did no work. Only
   a completed plan for this operation and range is evidence for a flush. *)
Inductive status := Done | Bounds | Alignment | Unsupported | Other.
Inductive decision := Applied | Invalid | NotSupported | Failed.
Inductive check := SameOperation | SameRange | HasIntent | HasDirtyEpoch.
Definition checks := [SameOperation; SameRange; HasIntent; HasDirtyEpoch].
Definition classify s := match s with Done => Applied | Bounds | Alignment => Invalid
 | Unsupported => NotSupported | Other => Failed end.
Definition receipt s (e:check->bool) := match classify s with
 | Applied => if forallb e checks then Applied else Failed | d=>d end.
Theorem applied_exactly s e : receipt s e=Applied <-> s=Done /\ forall c,e c=true.
Proof. unfold receipt; destruct s; simpl classify; try (split;[discriminate|intros [H _];discriminate]);
 destruct (forallb e checks) eqn:E.
 - rewrite forallb_forall in E. split;[intros _;split;auto;intro c;apply E;destruct c;cbn;auto|auto].
 - split;[discriminate|intros [_ H];assert (forallb e checks=true) by (apply forallb_forall;auto);congruence]. Qed.
Definition sync d (fua:bool) := match d with Applied=>fua|_=>false end.
Lemma refusal_preserved s e : s<>Done -> receipt s e=classify s /\ sync (receipt s e) true=false.
Proof. destruct s;cbn;intuition congruence. Qed.

(* The backend reports the image mutation, not a FUA or storage guarantee. *)
Definition changed s e := match receipt s e with Applied=>true | _=>false end.

(* The adapter takes both log lengths before the exclusive core call. Only
   the two suffixes produced by that call can corroborate its returned IDs. *)
From Stdlib Require Import Arith.PeanoNat.
Record entry := Row { id:nat; extent:nat; usable:bool }.
Definition confirms (wanted:option nat) range rows := match wanted,rows with
 | Some k,[r] => Nat.eqb k (id r) && Nat.eqb range (extent r) && usable r
 | _,_ => false end.
Lemma confirms_exact wanted range rows : confirms wanted range rows=true <->
 exists k,wanted=Some k /\ rows=[Row k range true].
Proof. destruct wanted as [k|],rows as [|[j q ok] tail];cbn;try (split;[discriminate|intros [? [? ?]];congruence]).
 destruct tail;cbn;[|split;[discriminate|intros [? [? ?]];congruence]].
 rewrite !andb_true_iff,!Nat.eqb_eq;split;[intros [[-> ->] ->];eauto|intros [i [[= <-] [= -> -> ->]]];auto]. Qed.
Lemma only_new previous wanted range rows : confirms wanted range (skipn (length previous) (previous++rows))=confirms wanted range rows.
Proof. induction previous;cbn;auto. Qed.
Definition observe same_op same_range want_i want_e range ins es c := match c with
 |SameOperation=>same_op|SameRange=>same_range|HasIntent=>confirms want_i range ins|HasDirtyEpoch=>confirms want_e range es end.
Theorem confirmed s op matched wi we r ins es : changed s (observe op matched wi we r ins es)=true <->
 s=Done /\ op=true /\ matched=true /\ (exists i,wi=Some i /\ ins=[Row i r true]) /\ (exists e,we=Some e /\ es=[Row e r true]).
Proof. unfold changed;remember (receipt s _) as d eqn:D;assert(H:d=Applied <-> s=Done /\ forall c,observe op matched wi we r ins es c=true) by (rewrite D;apply applied_exactly).
 assert(K:(forall c,observe op matched wi we r ins es c=true) <-> op=true /\ matched=true /\ (exists i,wi=Some i /\ ins=[Row i r true]) /\ (exists e,we=Some e /\ es=[Row e r true])).
 { rewrite <-!confirms_exact;split;[intro A;repeat split;[apply (A SameOperation)|apply (A SameRange)|apply (A HasIntent)|apply (A HasDirtyEpoch)]|intros [? [? [? ?]]] [];assumption]. }
 rewrite K in H;destruct d;intuition congruence. Qed.
