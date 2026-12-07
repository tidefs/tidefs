(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia.
Require BlockProjection.
Import ListNotations.
Local Open Scope N_scope.
Definition bytes n := n * BlockProjection.sector.
Definition limit := BlockProjection.limit.
Inductive gate := Nonempty | FileEnd | TransferLimit.
Definition gates := [Nonempty;FileEnd;TransferLimit].
Definition denied start count cap g := match g with
 | Nonempty=> count =? 0 | FileEnd=> limit <? bytes (start+count)
 | TransferLimit=>cap <? bytes count end.
Definition span start count cap := match find (denied start count cap) gates with
 | Some _=>None | None=>Some (bytes start,bytes count) end.
Theorem span_exact s n cap a b : span s n cap=Some(a,b) <->
 n<>0 /\ bytes (s+n)<=limit /\ bytes n<=cap /\ a=bytes s /\ b=bytes n.
Proof.
 unfold span,gates;cbn [find denied].
 destruct (N.eqb_spec n 0) as [Z|Z].
 - split;[discriminate|tauto].
 - destruct (N.ltb_spec limit (bytes (s+n))) as [L|L].
   + split;[discriminate|intuition lia].
   + destruct (N.ltb_spec cap (bytes n)) as [C|C].
     * split;[discriminate|intuition lia].
     * split;[intros [=];subst;auto 8|intros [_ [_ [_ [-> ->]]]];reflexivity].
Qed.
(* Rust widens both inputs before multiplication and addition. *)
Lemma widened_fits s n : s<2^64 -> n<2^32 -> bytes s+bytes n<2^128.
Proof. unfold bytes,BlockProjection.sector;change (s<18446744073709551616 -> n<4294967296 -> s*512+n*512<340282366920938463463374607431768211456);lia. Qed.
Theorem exact_end s n cap a b : span s n cap=Some(a,b) -> a+b=bytes (s+n) /\ a+b<=limit /\ b<=cap.
Proof. intro H;apply span_exact in H as [_ [L [C [-> ->]]]];unfold bytes in *;rewrite N.mul_add_distr_r in L|-*;auto. Qed.
Definition submit (action:N->N->bool) s n cap := match span s n cap with None=>false | Some (a,b)=>action a b end.
Theorem rejected_no_dispatch action s n cap : span s n cap=None -> submit action s n cap=false.
Proof. unfold submit;now intros ->. Qed.

(* The daemon additionally verifies geometry; both layers must deliver exactly
   the same bytes when the higher-level projection admits a request. *)
Theorem projection_agrees r a b : BlockProjection.backing_span r=Some(a,b) ->
 span (BlockProjection.start r) (BlockProjection.count r) b=Some(a,b).
Proof. intro H. apply BlockProjection.backing_span_exact in H as [A [E F]].
 unfold BlockProjection.admissible in A. apply span_exact. unfold bytes,limit.
 subst. intuition lia. Qed.

(* The capacity-checking discard wrapper historically accepts an ordinary
   empty range. Handle it locally, not by submitting an empty backend span.
   FUA discard remains subject to ordinary validation. *)
Definition empty_discard_noop count fua := (count =? 0) && negb fua.
Definition discard_wrapper {A:Type} (ok:A) (delegate:unit->A) count fua :=
 if empty_discard_noop count fua then ok else delegate tt.
Lemma empty_discard_exact count fua : empty_discard_noop count fua=true <-> count=0 /\ fua=false.
Proof. unfold empty_discard_noop; rewrite andb_true_iff,N.eqb_eq; destruct fua; simpl; intuition congruence. Qed.
Lemma empty_discard_local A (ok:A) delegate : discard_wrapper ok delegate 0 false=ok.
Proof. reflexivity. Qed.
Lemma other_discard_delegates A (ok:A) delegate count fua : count<>0 \/ fua=true ->
 discard_wrapper ok delegate count fua=delegate tt.
Proof. intros H. unfold discard_wrapper. destruct (empty_discard_noop count fua) eqn:E; [apply empty_discard_exact in E; intuition congruence|reflexivity]. Qed.
