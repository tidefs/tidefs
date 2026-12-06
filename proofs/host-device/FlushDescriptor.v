(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool.
Import ListNotations.
Local Open Scope N_scope.
(* Ordinary FLUSH only. Its sector is not a byte offset. The lower layer's
   flush result is an observation, not a proof of physical persistence. *)
Definition no_sector := 2^64-1.
Inductive refusal := Range | BufferAddress.
Definition gates := [Range; BufferAddress].
Definition invalid start count addr gate := match gate with
 | Range => negb (((start =? 0) || (start =? no_sector)) && (count =? 0))
 | BufferAddress => negb (addr =? 0) end.
Definition denied start count addr := find (invalid start count addr) gates.
Theorem admitted_exact s n a : denied s n a=None <->
 (s=0 \/ s=no_sector) /\ n=0 /\ a=0.
Proof. unfold denied,gates; cbn [find invalid].
 destruct (N.eqb_spec s 0), (N.eqb_spec s no_sector), (N.eqb_spec n 0), (N.eqb_spec a 0); cbn; intuition congruence. Qed.
Lemma range_precedes_address s n a : (s<>0 /\ s<>no_sector) \/ n<>0 -> denied s n a=Some Range.
Proof. unfold denied,gates;cbn [find invalid];destruct (N.eqb_spec s 0), (N.eqb_spec s no_sector), (N.eqb_spec n 0);cbn;intuition congruence. Qed.
Definition dispatch {R:Type} s n a (flush:unit->R) := match denied s n a with
 | None=>Some (flush tt) | Some _=>None end.
Lemma dispatch_exact {R} s n a (f:unit->R) r : dispatch s n a f=Some r <->
 (s=0 \/ s=no_sector) /\ n=0 /\ a=0 /\ r=f tt.
Proof. unfold dispatch;destruct (denied s n a) eqn:E.
 - split;[discriminate|intros [S [N [A _]]]]. assert (denied s n a=None) by (apply admitted_exact;auto). congruence.
 - apply admitted_exact in E;split;[intros [=];subst;tauto|intros [_ [_ [_ ->]]];reflexivity]. Qed.
