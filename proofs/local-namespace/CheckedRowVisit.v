(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require LinkedRows FileEditScope.
Import ListNotations.
Definition row := list N.
Local Opaque NamespacePath.ino.
Section Visitor.
Context {S:Type}.
Variable step:S->N->row->option S.
(* Result-level abstraction of Part::visit_linked. step may reject an operand;
   its temporary state is private. No irreversible actions in the callback. *)
Fixpoint visit (ks:list N) (rs:list row) (s:S) : option S := match ks,rs with
 | [],[]=>Some s | k::ks',r::rs'=>let i:=NamespacePath.ino r in
 if (k=?i)%N then match step s i r with Some t=>visit ks' rs' t|None=>None end else None
 | _,_=>None end.
Fixpoint each (rs:list row) (s:S) : option S := match rs with []=>Some s |r::rs'=>
 match step s (NamespacePath.ino r) r with Some t=>each rs' t |None=>None end end.
Theorem complete_keys ks rs s : visit ks rs s=if LinkedRows.pairs ks (map NamespacePath.ino rs) then each rs s else None.
Proof. revert rs s;induction ks as [|k ks IH];intros [|r rs] s;cbn [visit each map LinkedRows.pairs];try reflexivity;
 destruct (k=?NamespacePath.ino r)%N;cbn;[|reflexivity];destruct (step s (NamespacePath.ino r) r);[apply IH|destruct (LinkedRows.pairs _ _);reflexivity]. Qed.
Theorem wrong_keys ks rs s : ks<>map NamespacePath.ino rs -> visit ks rs s=None.
Proof. intros Ne;rewrite complete_keys;destruct (LinkedRows.pairs ks _) eqn:P;auto;apply LinkedRows.pairs_exact in P;congruence. Qed.
End Visitor.
Section Pick.
Context {A:Type} (q:N) (decode:row->option A).
Definition pick (s:option A) k r := if (k=?q)%N then option_map (@Some A) (decode r) else Some s.
Lemma off_target rs s : ~In q (map NamespacePath.ino rs) -> each pick rs s=Some s.
Proof. induction rs as [|r rs IH];[reflexivity|];cbn [map In each pick];intros H;unfold pick;destruct (N.eqb_spec (NamespacePath.ino r) q);[tauto|apply IH;tauto]. Qed.
Lemma one_target rs : NoDup (map NamespacePath.ino rs) -> forall s,each pick rs s=
 match FileEditScope.find_inode q rs with Some r=>option_map (@Some A) (decode r) |None=>Some s end.
Proof. induction rs as [|r rs IH];intros U s;[reflexivity|];inversion U as [|k ks Fresh Tail];subst;unfold FileEditScope.find_inode;cbn [each find];unfold pick at 1;
 destruct (N.eqb_spec (NamespacePath.ino r) q) as [E|Ne].
 - destruct (decode r);cbn;[apply off_target;congruence|reflexivity].
 - apply IH;exact Tail. Qed.
Definition expected rs := match FileEditScope.find_inode q rs with Some r=>option_map (@Some A) (decode r) |None=>Some None end.
Theorem target_exact ks rs : NoDup ks -> visit pick ks rs None=if LinkedRows.pairs ks (map NamespacePath.ino rs) then expected rs else None.
Proof. intros U;rewrite complete_keys;destruct (LinkedRows.pairs _ _) eqn:P;[apply LinkedRows.pairs_exact in P;subst;apply one_target;exact U|reflexivity]. Qed.
Theorem absent_only_after_all ks rs : NoDup ks -> (visit pick ks rs None=Some None <-> ks=map NamespacePath.ino rs /\ FileEditScope.find_inode q rs=None).
Proof. intros U;rewrite target_exact by exact U;destruct (LinkedRows.pairs _ _) eqn:P.
 - apply LinkedRows.pairs_exact in P;unfold expected;destruct (FileEditScope.find_inode q rs) as [r|];try destruct (decode r);cbn;intuition discriminate.
 - split;[discriminate|intros [E _];apply LinkedRows.pairs_exact in E;congruence]. Qed.
Theorem found_only_after_all ks rs a : NoDup ks -> (visit pick ks rs None=Some(Some a) <-> ks=map NamespacePath.ino rs /\ exists r,FileEditScope.find_inode q rs=Some r /\ decode r=Some a).
Proof. intros U;rewrite target_exact by exact U;destruct (LinkedRows.pairs _ _) eqn:P.
 - apply LinkedRows.pairs_exact in P;unfold expected;destruct (FileEditScope.find_inode q rs) as [r|];[destruct (decode r) as [v|] eqn:C|];cbn;split;try discriminate;try (intros [_ [u [[= <-] H]]];congruence);try (intros [_ [u [H _]]];discriminate);intros [= <-];split;auto;exists r;auto.
 - split;[discriminate|intros [E _];apply LinkedRows.pairs_exact in E;congruence]. Qed.
End Pick.
(* Relate the visitor to the typed directory. The standard library set yields
   unique ordered keys; LinkedRows.linked_exact supplies the model fact. *)
Theorem linked_selection {A} q (decode:row->option A) parent dr ir ns :
 Names.read_rows None parent dr=Some ns -> LinkedRows.gate parent dr ir=true ->
 visit (pick q decode) (LinkedRows.linked ns) ir None=expected q decode ir.
Proof. intros N G;pose proof (LinkedRows.linked_exact _ _ _ G) as [U _];unfold LinkedRows.gate in G;rewrite N in G;pose proof G as K;apply LinkedRows.pairs_exact in K;rewrite target_exact, G;[reflexivity|rewrite K;exact U]. Qed.
