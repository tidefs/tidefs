(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia.
Import ListNotations.
Local Open Scope N_scope.
Definition sector := 512.
Definition limit := 2^63-1.
Record request := Req { size:N; capacity:N; start:N; count:N }.
Definition unit r := size r / sector.
Definition first r := start r / unit r.
Definition blocks r := count r / unit r.
Inductive gate := Small | PartialSector | Empty | Misaligned | OffsetOverflow | Outside.
Definition gates := [Small; PartialSector; Empty; Misaligned; OffsetOverflow; Outside].
Definition fails r g := match g with
 | Small=>size r <? sector | PartialSector=>negb (size r mod sector =? 0)
 | Empty=>count r =? 0 | Misaligned=>negb ((start r mod unit r =? 0) && (count r mod unit r =? 0))
 | OffsetOverflow=>limit <? (start r+count r)*sector | Outside=>capacity r <? first r+blocks r end.
Definition project r := match find (fails r) gates with None=>Some (first r,blocks r) |Some _=>None end.
Definition admissible r := sector<=size r /\ size r mod sector=0 /\ count r<>0 /\
 start r mod unit r=0 /\ count r mod unit r=0 /\ (start r+count r)*sector<=limit /\ first r+blocks r<=capacity r.
Lemma no_fail r : find (fails r) gates=None <-> admissible r.
Proof.
 change ((if fails r Small then Some Small else if fails r PartialSector then Some PartialSector else if fails r Empty then Some Empty else if fails r Misaligned then Some Misaligned else if fails r OffsetOverflow then Some OffsetOverflow else if fails r Outside then Some Outside else None)=None <-> admissible r).
 assert (K: forall (c:bool) (x:gate) (rest:option gate), (if c then Some x else rest)=None <-> c=false /\ rest=None) by (destruct c;intuition discriminate).
 rewrite !K;unfold fails,admissible.
 rewrite !N.ltb_ge,!Bool.negb_false_iff,Bool.andb_true_iff,!N.eqb_eq,N.eqb_neq; tauto.
Qed.
Lemma accepted r a b : project r=Some(a,b) <-> admissible r /\ a=first r /\ b=blocks r.
Proof. unfold project;destruct (find (fails r) gates) eqn:E.
 - split;[discriminate|intros [A _];apply no_fail in A;congruence].
 - apply no_fail in E;split;[intros [=];auto|intros [_ [-> ->]];reflexivity].
Qed.
Lemma sector_nonzero : sector<>0. Proof. discriminate. Qed.
Theorem same_bytes r a b : project r=Some(a,b) ->
 0<b /\ a+b<=capacity r /\ a*size r=start r*sector /\ b*size r=count r*sector /\
 (a+b)*size r=(start r+count r)*sector /\ (a+b)*size r<=limit.
Proof. intro H;apply accepted in H as [[S [M [P [X [Y [L B]]]]]] [-> ->]].
 pose proof (proj2 (N.div_exact _ _ sector_nonzero) M) as G;fold (unit r) in G.
 assert (U:unit r<>0) by (intro K;rewrite K,N.mul_0_r in G; unfold sector in S;lia).
 pose proof (proj2 (N.div_exact _ _ U) X) as X';pose proof (proj2 (N.div_exact _ _ U) Y) as Y';fold (first r) in X';fold (blocks r) in Y'.
 assert (F:first r*size r=start r*sector) by (rewrite G at 1;rewrite X' at 1;ring).
 assert (C:blocks r*size r=count r*sector) by (rewrite G at 1;rewrite Y' at 1;ring).
 assert (E:(first r+blocks r)*size r=(start r+count r)*sector) by (rewrite !N.mul_add_distr_r,F,C;reflexivity).
 repeat split;try assumption;try lia;nia. Qed.
Theorem membership r a b byte : project r=Some(a,b) ->
 (a*size r<=byte<(a+b)*size r <-> start r*sector<=byte<(start r+count r)*sector).
Proof. intros H;apply same_bytes in H as [_ [_ [F [_ [E _]]]]];now rewrite F,E. Qed.
Theorem round_trip k cap a b : 0<k -> 0<b -> a+b<=cap -> (a*k+b*k)*sector<=limit ->
 project (Req (k*sector) cap (a*k) (b*k))=Some(a,b).
Proof. intros K B C L;apply accepted;unfold admissible,first,blocks,unit;cbn [size capacity start count].
 pose proof sector_nonzero as S;assert (Z:k<>0) by lia;rewrite (N.div_mul _ _ S),!(N.div_mul _ _ Z), (N.mod_mul _ _ S),!(N.mod_mul _ _ Z).
 repeat split;try assumption;try reflexivity;unfold sector in *;nia. Qed.

(* Direct backing I/O consumes bytes, whereas the volume backend consumes
   blocks. Project once: neither consumer may recompute a rounded quotient. *)
Definition backing_span r := option_map (fun ab => (fst ab * size r, snd ab * size r)) (project r).
Theorem backing_span_exact r off len : backing_span r=Some(off,len) <->
 admissible r /\ off=start r*sector /\ len=count r*sector.
Proof. unfold backing_span; destruct (project r) as [[a b]|] eqn:E; simpl.
 - pose proof (same_bytes _ _ _ E) as [_ [_ [X [Y _]]]].
   apply accepted in E as [A _]. rewrite X,Y; split; [intros [=];subst;auto|intros [_ [-> ->]];reflexivity].
 - split; [discriminate|intros [A _]]. apply no_fail in A. unfold project in E;rewrite A in E;discriminate. Qed.
